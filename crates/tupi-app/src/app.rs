use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::StreamExt;
use tupi_domain::{Event, Message, RequestId, Role, Session, ToolCall};
use tupi_kernel::{
    ChatRequest, Command, CommandError, CommandHandler, CommandOutcome, EventBus,
    ProviderEvent, ProviderRegistry, Query, QueryError, QueryHandler, QueryResult, ToolRegistry,
    WorkflowIndex,
};
use tupi_store::{MODELS_TTL_SECS, Store};

use crate::store::SessionStore;

const SESSION_ID: u64 = 1;

pub const MAX_TOOL_STEPS: usize = 30;

pub(crate) async fn run_tool(
    tools: &ToolRegistry,
    call: &ToolCall,
    cancel_flag: &Arc<AtomicBool>,
    in_flight: &Arc<tokio::sync::Notify>,
    in_flight_count: &Arc<AtomicUsize>,
) -> Result<String, String> {
    let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments)
        .map_err(|error| format!("argumento inválido: {error}"))?;
    let tool = tools
        .get(&call.name)
        .ok_or_else(|| format!("tool desconhecida: {}", call.name))?;

    let flag = Arc::clone(cancel_flag);
    let notify = Arc::clone(in_flight);
    let count = Arc::clone(in_flight_count);
    count.fetch_add(1, Ordering::SeqCst);

    struct InFlightGuard {
        count: Arc<AtomicUsize>,
        notify: Arc<tokio::sync::Notify>,
    }
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            if self.count.fetch_sub(1, Ordering::SeqCst) == 1 {
                self.notify.notify_waiters();
            }
        }
    }

    tokio::task::spawn_blocking(move || {
        let _guard = InFlightGuard { count, notify };
        tupi_kernel::with_tool_cancel(flag, || tool.call(arguments))
    })
    .await
    .map_err(|error| format!("falha ao executar tool: {error}"))?
    .map_err(|error| error.to_string())
}

pub(crate) fn describe_call(tools: &ToolRegistry, call: &ToolCall) -> String {
    serde_json::from_str::<serde_json::Value>(&call.arguments)
        .ok()
        .and_then(|arguments| {
            tools
                .get(&call.name)
                .map(|tool| tool.describe_call(&arguments))
        })
        .unwrap_or_else(|| call.arguments.clone())
}

fn close_unanswered(session: &SessionStore, pending: &Mutex<Vec<ToolCall>>, reason: &str) {
    let calls = std::mem::take(&mut *pending.lock().unwrap());
    for call in calls {
        let _ = session.record_tool(
            Message::tool(call.id.clone(), reason),
            &call,
            reason,
            false,
            std::time::Duration::ZERO,
        );
    }
}

pub(crate) fn summarize(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let mut summary: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        summary.push('…');
    }
    summary
}

/// Soma tokens reportados pelo provedor preservando `None` como "não
/// reportado": o primeiro valor visto abre o total, os seguintes acumulam.
/// Mensagem de falha que o usuário vê. Erro de cota carrega o horário de
/// reset junto (`reset` é relativo, em segundos): sem isso o turno morre com
/// um "quota esgotada" e o usuário retenta às cegas.
pub(crate) fn failure_text(error: &tupi_kernel::ProviderError) -> String {
    let text = error.to_string();
    match error {
        tupi_kernel::ProviderError::QuotaExhausted {
            reset: Some(seconds),
            ..
        } => format!(
            "{text} — reset em {seconds}s ({}); nada é reenviado automaticamente",
            reset_clock(*seconds)
        ),
        tupi_kernel::ProviderError::QuotaExhausted { reset: None, .. } => {
            format!("{text} — reset sem horário informado; nada é reenviado automaticamente")
        }
        _ => text,
    }
}

/// Relógio (UTC) em que a cota volta, a partir do reset relativo.
fn reset_clock(seconds: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let at = now.saturating_add(seconds) % 86_400;
    format!("às {:02}:{:02} UTC", at / 3_600, (at % 3_600) / 60)
}

fn add_tokens(total: Option<u64>, value: Option<u64>) -> Option<u64> {
    match (total, value) {
        (Some(total), Some(value)) => Some(total + value),
        (None, value) => value,
        (total, None) => total,
    }
}

/// Escala entre o que o provider cobra e o que o app estima, em partes por
/// milhão: `SCALE_ONE` significa estimativa exata. O template do provedor
/// cobra tokens que o histórico não mostra (envelope de tool call, envelope de
/// mensagem), então o único número confiável é o `prompt_tokens` devolvido por
/// ele. A escala usa esse número como verdade e encolhe o orçamento de
/// planejamento quando o app subestima — sem constante de calibração chutada.
const SCALE_ONE: u64 = 1_000_000;
const SCALE_MIN: u64 = 500_000;
const SCALE_MAX: u64 = 4_000_000;

/// Reemissões automáticas quando o provedor corta a resposta no teto de tokens.
/// Duas bastam para uma resposta grande dividida em pedaços; mais que isso
/// viraria loop gastando contexto sem ganho.
const MAX_TRUNCATION_RETRIES: usize = 2;

fn observed_scale(estimated: usize, charged: u64) -> Option<u64> {
    if estimated == 0 || charged == 0 {
        return None;
    }
    let scale = estimated as u128 * SCALE_ONE as u128 / charged as u128;
    Some(scale.clamp(SCALE_MIN as u128, SCALE_MAX as u128) as u64)
}

/// Escala em vigor dentro do turno: só desce.
///
/// Corrigir subestimativa é urgente — se o provider cobrou mais do que o app
/// estimou, o próximo passo planeja com o número medido, sem esperar média. O
/// caminho de subida é o caro: planejar com orçamento maior reabre a poda no
/// meio do turno e troca o request a cada passo, então subir fica reservado
/// para a virada de turno (`next_scale_at_turn_boundary`).
fn next_scale_in_turn(current: u64, observed: Option<u64>) -> u64 {
    match observed {
        Some(observed) if observed < current => observed.clamp(SCALE_MIN, SCALE_MAX),
        _ => current.clamp(SCALE_MIN, SCALE_MAX),
    }
}

/// Escala na virada de turno: a única janela em que ela pode subir.
///
/// A observação do turno anterior já foi aplicada para baixo passo a passo e
/// não é guardada; sem ela, a subida é relaxar meio caminho de volta ao neutro
/// (`SCALE_ONE`, estimativa exata) em vez de saltar de uma vez. Um turno novo
/// absorve a correção devagar e o orçamento não troca a cada passo.
fn next_scale_at_turn_boundary(current: u64) -> u64 {
    let current = current.clamp(SCALE_MIN, SCALE_MAX);
    let step = (SCALE_ONE as i128 - current as i128) / 2;
    (current as i128 + step).clamp(SCALE_MIN as i128, SCALE_MAX as i128) as u64
}

fn scaled_budget(budget: usize, scale: u64) -> usize {
    ((budget as u128 * scale as u128) / SCALE_ONE as u128).min(usize::MAX as u128) as usize
}

/// Converte a estimativa em unidades do histórico para tokens reais, usando
/// a escala observada (`estimado / real`).
fn scaled_estimate(estimate: usize, scale: u64) -> usize {
    ((estimate as u128 * SCALE_ONE as u128) / scale.max(1) as u128).min(usize::MAX as u128) as usize
}

/// Piso fixo de um passo: o que sai no request mesmo quando o histórico cabe
/// inteiro. A poda não toca em nenhuma destas partes, então elas competem com
/// o histórico pelo mesmo teto.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StepFixedTokens {
    /// Schema JSON das tools do passo (0 no passo final, que vai sem tools).
    tool_schema: usize,
    /// Bloco de memória do turno (`begin_turn`).
    memory: usize,
    /// Manifesto do que já veio antes deste turno.
    manifest: usize,
    /// Prefixo: sistema + workflows + `AGENTS.md`.
    prefix: usize,
    /// Aviso de freio de passos, quando presente.
    warning: usize,
}

impl StepFixedTokens {
    /// Único ponto que soma o piso fixo; `plan_context` recebe este total.
    /// O schema é ~1/3 dele — chamar o total de `tool_tokens` é o que faz a
    /// subtração do prefixo desaparecer na próxima refatoração.
    fn total(&self) -> usize {
        self.tool_schema
            .saturating_add(self.memory)
            .saturating_add(self.manifest)
            .saturating_add(self.prefix)
            .saturating_add(self.warning)
    }

    /// Soma das quatro partes que têm teto declarado. O aviso de freio fica de
    /// fora: ele é transitório (só aparece no fim do turno) e não é piso.
    fn declared_total(&self) -> usize {
        self.tool_schema
            .saturating_add(self.memory)
            .saturating_add(self.manifest)
            .saturating_add(self.prefix)
    }
}

/// Aviso de piso fixo: no máximo um por turno.
///
/// O declarado é o teto combinado das quatro partes não podáveis de um passo
/// (schema de tools, prefixo, memória e manifesto). O medido muda de passo para
/// passo, então comparar a cada passo repetiria o mesmo aviso vinte vezes no
/// mesmo turno — daí a guarda. Declarado zero significa nada declarado.
///
/// A guarda é criada no começo do turno e consumida em cada passo; enquanto o
/// piso declarado não entrar em `configs/context.ron`, ela não é chamada pelo
/// laço e por isso o `dead_code` fica silenciado aqui.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default)]
struct FixedFloorWatch {
    declared: usize,
    warned: bool,
}

impl FixedFloorWatch {
    fn new(declared: usize) -> Self {
        Self {
            declared,
            warned: false,
        }
    }

    /// Texto do aviso na primeira vez que o piso medido passa do declarado;
    /// `None` nas repetições do turno e quando o passo cabe no teto.
    fn observe(&mut self, fixed: &StepFixedTokens) -> Option<String> {
        if self.warned || self.declared == 0 {
            return None;
        }
        let measured = fixed.declared_total();
        if measured <= self.declared {
            return None;
        }
        self.warned = true;
        Some(format!(
            "piso fixo do passo em {measured} tokens acima do teto declarado de {}: schema {}, prefixo {}, memória {}, manifesto {} — a diferença sai do histórico podável",
            self.declared, fixed.tool_schema, fixed.prefix, fixed.memory, fixed.manifest
        ))
    }
}

/// Plano do passo: quanto do histórico cabe, dado o piso fixo do passo.
///
/// `fixed_tokens` é todo o custo do passo que não é histórico podável — schema
/// de tools, bloco de memória do turno, manifesto do turno anterior, prefixo
/// (sistema + workflows + `AGENTS.md`) e aviso de freio — somado num ponto só
/// (`StepFixedTokens::total`). Ele é subtraído do teto *antes* de derivar o
/// alvo de mensagens: com piso grande, um alvo não escalado colapsa o runway
/// de amortização e a poda passa a agir em quase todo passo.
fn plan_context(
    messages: &[Message],
    context_budget: usize,
    context_target: usize,
    recent_results: usize,
    fixed_tokens: usize,
) -> tupi_domain::context::Plan {
    if context_budget == 0 {
        return tupi_domain::context::plan_amortized_with(messages, 0, 0, recent_results);
    }

    let message_budget = context_budget.saturating_sub(fixed_tokens).max(1);
    let message_target = match context_target {
        0 => message_budget.saturating_mul(2) / 5,
        target => {
            ((message_budget as u128 * target.min(context_budget) as u128) / context_budget as u128)
                as usize
        }
    };

    tupi_domain::context::plan_amortized_with(
        messages,
        message_budget,
        message_target,
        recent_results,
    )
}

fn tool_spec_tokens(specs: &[tupi_kernel::ToolSpec]) -> usize {
    let payload = tupi_kernel::tools_payload(specs);
    let json = serde_json::to_string(&payload).unwrap_or_default();
    tupi_domain::tokens::estimate_tokens(&json)
}

/// O orçamento configurado é de entrada. No CUDA, a entrada e a saída
/// disputam a mesma janela do motor.
fn turn_token_limits(
    budget: usize,
    target: usize,
    max_tokens: usize,
    cuda_window: Option<usize>,
) -> (usize, usize, usize) {
    let Some(window) = cuda_window else {
        return (budget, target, max_tokens);
    };
    let output = tupi_providers::local::cuda_output_limit(max_tokens);
    let input = window.saturating_sub(output);
    let input = if budget == 0 { input } else { budget.min(input) };
    (input, target.min(input), output)
}

#[cfg(test)]
mod local_turn_budget_tests {
    use super::turn_token_limits;

    #[test]
    fn cuda_turn_reserves_output_within_the_engine_window() {
        assert_eq!(
            turn_token_limits(64_000, 16_000, 6_000, Some(8192)),
            (7168, 7168, 1024)
        );
        assert_eq!(
            turn_token_limits(3_000, 0, 512, Some(8192)),
            (3000, 0, 512)
        );
        assert_eq!(
            turn_token_limits(0, 0, 0, Some(8192)),
            (7168, 0, 1024)
        );
    }

    #[test]
    fn turn_without_a_cuda_window_keeps_its_configuration() {
        assert_eq!(
            turn_token_limits(64_000, 16_000, 6_000, None),
            (64_000, 16_000, 6_000)
        );
    }
}

struct StreamHandle {
    request_id: RequestId,
    task: tokio::task::JoinHandle<()>,
    partial: Arc<Mutex<String>>,
    cancel_flag: Arc<AtomicBool>,
    in_flight: Arc<tokio::sync::Notify>,
    in_flight_count: Arc<AtomicUsize>,
}

pub mod context {
    //! Janela de contexto por modelo.
    //!
    //! `configs/context.ron` define o default global; `ai.project.json` pode
    //! declarar, por modelo, uma `context_window` que substitui esse teto. A
    //! chave é `provider/modelo`, com fallback para apenas o nome do modelo.

    use std::collections::BTreeMap;

    /// Tetos de contexto efetivos de um modelo.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ContextLimits {
        /// Teto de tokens estimados do contexto enviado ao modelo.
        pub budget: usize,
        /// Alvo da poda amortizada. Zero pede o padrão de 2/5 do teto.
        pub target: usize,
        /// Quantos resultados de tool recentes ficam inteiros na poda.
        pub recent_results: usize,
    }

    impl ContextLimits {
        /// Default global, o mesmo que `configs/context.ron` entrega.
        pub fn global() -> Self {
            Self {
                budget: tupi_domain::context::DEFAULT_CONTEXT_TOKENS,
                target: 0,
                recent_results: tupi_domain::context::DEFAULT_RECENT_RESULTS_KEPT,
            }
        }
    }

    impl Default for ContextLimits {
        fn default() -> Self {
            Self::global()
        }
    }

    /// Entrada `models.<chave>` de `ai.project.json`.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ModelContext {
        /// Janela de contexto do modelo, em tokens. Zero ou ausente usa o
        /// default global.
        pub context_window: Option<usize>,
    }

    /// Default global somado às janelas declaradas por modelo.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct ContextProfile {
        /// Default vindo de `configs/context.ron`.
        pub base: ContextLimits,
        /// Janelas declaradas por `provider/modelo` ou apenas `modelo`.
        pub models: BTreeMap<String, ModelContext>,
    }

    impl ContextProfile {
        /// Perfil com o default global e nenhuma entrada por modelo.
        pub fn new(base: ContextLimits) -> Self {
            Self {
                base,
                models: BTreeMap::new(),
            }
        }

        /// Declara a janela de um modelo. Ausente ou zero mantém o default.
        pub fn with_model(mut self, key: impl Into<String>, context_window: Option<usize>) -> Self {
            self.models
                .insert(key.into(), ModelContext { context_window });
            self
        }

        /// Tetos efetivos de `provider` + `model`.
        ///
        /// Precedência: `provider/modelo` exato, depois apenas `modelo`, depois
        /// o default global. `recent_results` sempre vem da base.
        pub fn resolve(&self, provider: &str, model: &str) -> ContextLimits {
            let window = self
                .lookup(&format!("{provider}/{model}"))
                .or_else(|| self.lookup(model));

            match window {
                Some(window) if window > 0 => ContextLimits {
                    budget: window,
                    target: target_for(window, self.base),
                    recent_results: self.base.recent_results,
                },
                _ => self.base,
            }
        }

        fn lookup(&self, key: &str) -> Option<usize> {
            self.models.get(key).and_then(|entry| entry.context_window)
        }
    }

    /// Alvo proporcional ao default, sem nunca exceder o teto efetivo.
    fn target_for(window: usize, base: ContextLimits) -> usize {
        let target = if base.budget == 0 || base.target == 0 {
            window.saturating_mul(2) / 5
        } else {
            ((window as u128) * (base.target as u128) / (base.budget as u128)) as usize
        };

        target.min(window)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn base(budget: usize, target: usize, recent_results: usize) -> ContextLimits {
            ContextLimits {
                budget,
                target,
                recent_results,
            }
        }

        #[test]
        fn an_exact_provider_model_entry_wins_over_the_model_fallback() {
            let profile = ContextProfile::new(base(64_000, 32_000, 6))
                .with_model("deepseek/deepseek-flash", Some(128_000))
                .with_model("deepseek-flash", Some(8_000));

            let limits = profile.resolve("deepseek", "deepseek-flash");

            assert_eq!(limits.budget, 128_000);
            assert_eq!(limits.target, 64_000);
            assert_eq!(limits.recent_results, 6);
        }

        #[test]
        fn a_model_only_entry_applies_to_every_provider() {
            let profile = ContextProfile::new(base(64_000, 32_000, 6))
                .with_model("outro/modelo", Some(1_000))
                .with_model("deepseek-flash", Some(16_000));

            let limits = profile.resolve("deepseek", "deepseek-flash");

            assert_eq!(limits.budget, 16_000);
            assert_eq!(limits.target, 8_000);
        }

        #[test]
        fn without_an_entry_the_base_is_kept() {
            let profile = ContextProfile::new(base(64_000, 32_000, 6));

            assert_eq!(
                profile.resolve("deepseek", "deepseek-flash"),
                base(64_000, 32_000, 6)
            );
        }

        #[test]
        fn a_zero_window_keeps_the_base() {
            let profile =
                ContextProfile::new(base(64_000, 32_000, 6)).with_model("deepseek-flash", Some(0));

            assert_eq!(
                profile.resolve("deepseek", "deepseek-flash"),
                base(64_000, 32_000, 6)
            );
        }

        #[test]
        fn a_zero_budget_base_falls_back_to_two_fifths() {
            let profile =
                ContextProfile::new(base(0, 0, 6)).with_model("deepseek-flash", Some(10_000));

            let limits = profile.resolve("deepseek", "deepseek-flash");

            assert_eq!(limits.budget, 10_000);
            assert_eq!(limits.target, 4_000);
        }

        #[test]
        fn a_zero_target_base_falls_back_to_two_fifths() {
            let profile =
                ContextProfile::new(base(64_000, 0, 6)).with_model("deepseek-flash", Some(10_000));

            assert_eq!(profile.resolve("deepseek", "deepseek-flash").target, 4_000);
        }

        #[test]
        fn the_target_never_exceeds_the_effective_budget() {
            let profile = ContextProfile::new(base(8_000, 10_000, 6))
                .with_model("deepseek-flash", Some(4_000));

            let limits = profile.resolve("deepseek", "deepseek-flash");

            assert_eq!(limits.budget, 4_000);
            assert_eq!(limits.target, 4_000);
        }
    }
}

pub struct App {
    session: Arc<SessionStore>,
    registry: ProviderRegistry,
    provider_id: Arc<Mutex<String>>,
    model: Mutex<String>,
    events: EventBus,
    store: Option<Arc<Store>>,
    /// Persistência dos planos SDD; separada do redb de settings/modelos.
    sdd_store: Option<Arc<dyn tupi_tools::sdd::SddStore>>,
    tools: ToolRegistry,
    subagents: Option<Arc<tupi_tools::subagents::DelegateTool>>,
    pending: Arc<Mutex<Vec<ToolCall>>>,
    next_request: AtomicU64,
    active: Arc<AtomicU64>,
    current: Arc<Mutex<Option<StreamHandle>>>,
    prefix: String,
    show_prompts: AtomicBool,
    /// Esforço de raciocínio da sessão, em `crate::thinking::code`. Lido a cada
    /// passo do turno para o `ChatRequest`; `auto` omite o campo no provider.
    thinking: Arc<std::sync::atomic::AtomicU8>,
    max_tool_steps: usize,
    /// Teto de tokens por resposta do modelo. Zero deixa o padrão do provedor.
    max_tokens: usize,
    /// Teto de tokens estimados do contexto enviado ao modelo. Zero desliga a
    /// poda e volta ao comportamento antigo (histórico inteiro, sempre).
    context_budget: AtomicUsize,
    /// Alvo da poda amortizada. Zero pede o padrão de 2/5 do teto.
    context_target: AtomicUsize,
    /// Quantos resultados de tool recentes ficam inteiros na poda.
    context_recent_results: AtomicUsize,
    /// Default global e janelas por modelo; resolve o budget efetivo de cada
    /// troca de modelo/provider.
    context_profile: Arc<context::ContextProfile>,
    /// Gancho que completa o `ai.project.json` com a janela do modelo em uso.
    /// `None` nos construtores de teste: nada toca em disco por acidente.
    model_recorder: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
    /// Correção do orçamento observada no provider (real/estimado em ppm).
    token_scale: Arc<AtomicU64>,
    /// Workflows que /workflows/<nome> pode invocar. Vazio por padrão para
    /// que os construtores existentes não dependam do disco.
    workflows: Arc<dyn WorkflowIndex>,
    /// Telemetria estruturada. Desligada por padrão; main liga explicitamente.
    telemetry: crate::telemetry::Telemetry,
    /// Memória do repositório; desligada até with_memory.
    memory: Arc<crate::memory::Memory>,
    /// Diretório do artefato de depuração com a última mensagem e o payload.
    /// `None` desliga a gravação (testes e construtores antigos).
    debug_dir: Option<std::path::PathBuf>,
    mode: Arc<std::sync::atomic::AtomicU8>,
    /// O fluxo SDD já começou nesta sessão: Shift+Tab fica travado até o
    /// `sdd(action="close")` ou `/new`.
    sdd_flow_started: Arc<AtomicBool>,
    repo_key: Option<String>,
    /// Archive das sessões do repositório; `None` nos construtores de teste.
    session_archive: Mutex<Option<Arc<dyn crate::sessions::SessionArchive>>>,
    /// Evita repetir o aviso de falha de gravação a cada mensagem do turno.
    persist_error_reported: Arc<AtomicBool>,
    /// Uma conexão por vez; o guarda é liberado no fim da tarefa.
    connect_in_flight: Arc<AtomicBool>,
    openrouter_config_initializer: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
}
const SDD_LOCK_NOTICE: &str = "SDD em andamento — conclua o fluxo antes de trocar de modo";

/// Garante que dois `/connect` não corram juntos e gravem credencial fora de
/// ordem. Liberado no `Drop`, inclusive quando a validação falha.
struct ConnectGuard {
    flag: Arc<AtomicBool>,
}

impl ConnectGuard {
    fn acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

impl App {
    pub fn new(
        registry: ProviderRegistry,
        provider_id: impl Into<String>,
        model: String,
        events: EventBus,
    ) -> Arc<Self> {
        Self::with_store(registry, provider_id, model, events, None)
    }

    pub fn with_repo_key(mut self: Arc<Self>, repo_key: String) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").repo_key = Some(repo_key);
        self
    }

    pub fn with_openrouter_config_initializer(
        mut self: Arc<Self>,
        initializer: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").openrouter_config_initializer =
            Some(initializer);
        self
    }

    pub fn with_sdd_store(
        mut self: Arc<Self>,
        store: Arc<dyn tupi_tools::sdd::SddStore>,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").sdd_store = Some(store);
        self
    }

    pub fn with_mode_cell(
        mut self: Arc<Self>,
        mode: Arc<std::sync::atomic::AtomicU8>,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").mode = mode;
        self
    }

    /// Compartilha a célula do request id com quem roda trabalho fora do
    /// pipeline (o executor SDD), para os eventos caírem no turno certo.
    pub fn with_active_cell(self: Arc<Self>, _cell: Arc<AtomicU64>) -> Arc<Self> {
        let mut app = self;
        Arc::get_mut(&mut app).expect("App recém-criado").active = _cell;
        app
    }

    pub fn with_session_archive(
        self: Arc<Self>,
        archive: Arc<dyn crate::sessions::SessionArchive>,
    ) -> Arc<Self> {
        *self.session_archive.lock().unwrap() = Some(archive.clone());
        self.session.attach_archive(archive);
        self
    }

    pub fn mode(&self) -> tupi_kernel::AgentMode {
        tupi_kernel::AgentMode::from_u8(self.mode.load(Ordering::SeqCst))
    }

    /// Esforço de raciocínio aplicado à sessão; `auto` omite o campo no provider.
    pub fn thinking(&self) -> tupi_domain::ThinkingMode {
        crate::thinking::from_code(self.thinking.load(Ordering::SeqCst))
    }

    /// Padrão do repositório (`configs/thinking.ron`), injetado por quem monta o
    /// `App`. Não toca em redb: o que já está gravado na sessão continua valendo.
    pub fn with_thinking(mut self: Arc<Self>, mode: tupi_domain::ThinkingMode) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .thinking
            .store(crate::thinking::code(mode), Ordering::SeqCst);
        self
    }

    /// `/effort <modo>` e `ctrl+t`: grava em redb antes de trocar o atômico,
    /// para o nível exibido ser sempre o que sobrevive ao restart.
    fn set_thinking(
        &self,
        mode: tupi_domain::ThinkingMode,
    ) -> Result<CommandOutcome, CommandError> {
        if let Some(store) = self.store.as_ref()
            && let Err(error) =
                store.save_setting(crate::thinking::THINKING_KEY, crate::thinking::value(mode))
        {
            return Err(CommandError::Internal(format!(
                "falha ao gravar a configuração de esforço: {error}"
            )));
        }

        self.thinking
            .store(crate::thinking::code(mode), Ordering::SeqCst);
        self.events.publish(Event::Notice {
            message: format!("esforço de raciocínio: {mode}"),
        });
        Ok(CommandOutcome::ThinkingChanged { mode })
    }

    fn apply_mode(&self, mode: tupi_kernel::AgentMode) -> Result<CommandOutcome, CommandError> {
        if self.active.load(Ordering::SeqCst) != 0 {
            return Err(CommandError::Busy);
        }
        if self.mode() == tupi_kernel::AgentMode::Sdd
            && mode != tupi_kernel::AgentMode::Sdd
            && self.sdd_flow_started.load(Ordering::SeqCst)
            && tupi_kernel::sdd_config().planning.lock_mode_on_open
        {
            self.events.publish(Event::Notice {
                message: SDD_LOCK_NOTICE.to_string(),
            });
            return Ok(CommandOutcome::Noop);
        }
        self.mode.store(mode.as_u8(), Ordering::SeqCst);
        self.events.publish(Event::ModeChanged { mode });
        Ok(CommandOutcome::ModeChanged { mode })
    }

    /// `/sdd <slug>`: reativa o plano persistido, injeta o contexto no
    /// histórico e devolve o controle ao usuário. Não abre turno.
    ///
    /// Plano `Draft` volta para o modo SDD (planejamento). Plano `Closed` já
    /// tem spec fechada, então retoma direto em execução com o handoff — o
    /// mesmo estado que `sdd(action="close")` deixa. Sem isso o usuário ficaria
    /// preso no modo SDD, onde `sdd` recusa tanto `close` quanto `execute`.
    fn resume_sdd(&self, slug: &str) -> Result<CommandOutcome, CommandError> {
        let slug = slug.trim();
        if slug.is_empty() {
            return Err(CommandError::Internal("uso: /sdd <slug>".to_string()));
        }
        if self.active.load(Ordering::SeqCst) != 0 {
            return Err(CommandError::Busy);
        }

        let store = self.sdd_store.as_ref().ok_or_else(|| {
            CommandError::Internal(
                "retomada de plano SDD indisponível: app sem SddStore".to_string(),
            )
        })?;
        // `FsSddStore` ignora o repo_key hoje, então a ausência dele não
        // impede a retomada.
        let repo_key = self.repo_key.clone().unwrap_or_default();
        let plan = store
            .load(&repo_key, slug)
            .map_err(CommandError::Internal)?
            .ok_or_else(|| {
                CommandError::Internal(format!("plano SDD `{slug}` não existe em .tupi/sdd"))
            })?;
        let status = match plan.status {
            tupi_tools::sdd::SddPlanStatus::Completed => Some("completed"),
            tupi_tools::sdd::SddPlanStatus::Draft
            | tupi_tools::sdd::SddPlanStatus::Closed
            | tupi_tools::sdd::SddPlanStatus::Failed => None,
        };
        if let Some(status) = status {
            return Err(CommandError::Internal(format!(
                "plano SDD `{slug}` está {status} e não pode ser retomado"
            )));
        }

        // Rascunho volta ao planejamento. Plano já fechado (ou cuja execução
        // falhou) retoma direto em execução com o handoff — o mesmo estado que
        // `sdd(action="close")` deixa, e o único em que `execute` funciona.
        let execution_resume = matches!(
            plan.status,
            tupi_tools::sdd::SddPlanStatus::Closed | tupi_tools::sdd::SddPlanStatus::Failed
        );
        let target = if execution_resume {
            tupi_kernel::AgentMode::Execution
        } else {
            tupi_kernel::AgentMode::Sdd
        };
        if target != tupi_kernel::AgentMode::Sdd
            && self.mode() == tupi_kernel::AgentMode::Sdd
            && self.sdd_flow_started.load(Ordering::SeqCst)
        {
            return Err(CommandError::Internal(
                "conclua o SDD em andamento antes de retomar outro plano".to_string(),
            ));
        }

        // Grava o slug ativo antes de mudar o modo e desfaz se a troca falhar:
        // um comando recusado não pode deixar o store apontando para o plano.
        let previous_active = store
            .active_slug(&repo_key)
            .map_err(CommandError::Internal)?;
        store
            .set_active_slug(&repo_key, Some(&plan.slug))
            .map_err(CommandError::Internal)?;
        if let Err(error) = self.apply_mode(target) {
            let _ = store.set_active_slug(&repo_key, previous_active.as_deref());
            return Err(error);
        }
        // Só o planejamento trava a saída do modo; a execução é livre.
        self.sdd_flow_started
            .store(target == tupi_kernel::AgentMode::Sdd, Ordering::SeqCst);

        let open_tasks = plan
            .tasks
            .iter()
            .filter(|task| task.status != tupi_tools::sdd::SddTaskStatus::Done)
            .count();
        let brief = if execution_resume {
            crate::sdd::format_execution_handoff(&plan)
        } else {
            crate::sdd::format_resume_brief(&plan)
        };
        let _ = self.session.record_synthetic(Message::user(brief));

        // A TUI limpa o notice ao aplicar `ModeChanged`; publicar o aviso
        // depois do evento garante que ele sobreviva à atualização do rodapé.
        let message = if execution_resume {
            format!(
                "SDD retomado em execução: {} (`{}`) · {open_tasks} task(s) aberta(s) — digite \"continue\"",
                plan.title, plan.slug
            )
        } else {
            format!(
                "SDD retomado: {} (`{}`) · {open_tasks} task(s) aberta(s) — digite \"continue\"",
                plan.title, plan.slug
            )
        };
        self.events.publish(Event::Notice { message });

        Ok(CommandOutcome::SddResumed {
            slug: plan.slug,
            title: plan.title,
            mode: target,
            open_tasks,
        })
    }

    pub fn with_store(
        registry: ProviderRegistry,
        provider_id: impl Into<String>,
        model: String,
        events: EventBus,
        store: Option<Arc<Store>>,
    ) -> Arc<Self> {
        Self::with_tools(
            registry,
            provider_id,
            model,
            events,
            store,
            ToolRegistry::new(),
            String::new(),
        )
    }

    pub fn with_tools(
        registry: ProviderRegistry,
        provider_id: impl Into<String>,
        model: String,
        events: EventBus,
        store: Option<Arc<Store>>,
        tools: ToolRegistry,
        prefix: String,
    ) -> Arc<Self> {
        let show_prompts = store
            .as_ref()
            .and_then(
                |store| match store.setting(crate::debug::SHOW_PROMPTS_KEY) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(%error, "falha ao ler a configuração de debug");
                        None
                    }
                },
            )
            .is_some_and(|value| crate::debug::enabled(Some(value.as_str())));

        // O padrão do repositório chega por `with_thinking`; o que a sessão
        // gravou em redb vence, para a escolha sobreviver ao restart.
        let thinking = store
            .as_ref()
            .and_then(
                |store| match store.setting(crate::thinking::THINKING_KEY) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(%error, "falha ao ler o esforço de raciocínio");
                        None
                    }
                },
            )
            .map(|value| crate::thinking::saved(Some(value.as_str())))
            .unwrap_or_default();

        Self::sync_connected_providers(&registry, store.as_ref());

        let app = Arc::new(Self {
            session: Arc::new(SessionStore::new(SESSION_ID)),
            registry,
            provider_id: Arc::new(Mutex::new(provider_id.into())),
            model: Mutex::new(model),
            events,
            next_request: AtomicU64::new(1),
            active: Arc::new(AtomicU64::new(0)),
            current: Arc::new(Mutex::new(None)),
            store,
            sdd_store: None,
            tools,
            subagents: None,
            pending: Arc::new(Mutex::new(Vec::new())),
            prefix,
            show_prompts: AtomicBool::new(show_prompts),
            thinking: Arc::new(std::sync::atomic::AtomicU8::new(crate::thinking::code(
                thinking,
            ))),
            max_tool_steps: MAX_TOOL_STEPS,
            max_tokens: 0,
            context_budget: AtomicUsize::new(tupi_domain::context::DEFAULT_CONTEXT_TOKENS),
            context_target: AtomicUsize::new(0),
            context_recent_results: AtomicUsize::new(
                tupi_domain::context::DEFAULT_RECENT_RESULTS_KEPT,
            ),
            context_profile: Arc::new(context::ContextProfile::default()),
            model_recorder: None,
            token_scale: Arc::new(AtomicU64::new(SCALE_ONE)),
            workflows: Arc::new(crate::workflow::EmptyIndex),
            telemetry: crate::telemetry::Telemetry::disabled(),
            memory: Arc::new(crate::memory::Memory::disabled()),
            debug_dir: None,
            mode: Arc::new(std::sync::atomic::AtomicU8::new(
                tupi_kernel::AgentMode::Execution.as_u8(),
            )),
            sdd_flow_started: Arc::new(AtomicBool::new(false)),
            repo_key: None,
            session_archive: Mutex::new(None),
            persist_error_reported: Arc::new(AtomicBool::new(false)),
            connect_in_flight: Arc::new(AtomicBool::new(false)),
            openrouter_config_initializer: None,
        });
        app.apply_context();
        app
    }

    pub fn with_subagents(
        mut self: Arc<Self>,
        delegates: Arc<tupi_tools::subagents::DelegateTool>,
    ) -> Arc<Self> {
        let app = Arc::get_mut(&mut self).expect("App recém-criado");
        app.tools = tupi_tools::subagents::coordinator_tools(
            std::mem::take(&mut app.tools), delegates.clone(),
        );
        app.subagents = Some(delegates);
        self
    }

    /// Liga o catálogo de workflows lido do projeto, em `tupi-tools`.
    pub fn with_workflows(mut self: Arc<Self>, workflows: Arc<dyn WorkflowIndex>) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").workflows = workflows;
        self
    }

    /// `/workflows/<nome> [pedido]`: injeta os passos como turno do usuário.
    ///
    /// Nome desconhecido não vira chamada ao modelo: devolve o erro com a lista
    /// do que existe, que a TUI mostra sem gastar tokens.
    pub fn with_debug_dir(mut self: Arc<Self>, dir: std::path::PathBuf) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").debug_dir = Some(dir);
        self
    }

    fn run_workflow(&self, name: &str, extra: &str) -> Result<CommandOutcome, CommandError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CommandError::Internal(
                "uso: /workflows/<nome> [pedido]".to_string(),
            ));
        }
        let Some(workflow) = self.workflows.find(name) else {
            let names: Vec<String> = self
                .workflows
                .list()
                .iter()
                .map(|workflow| workflow.name.clone())
                .collect();
            return Err(CommandError::Internal(if names.is_empty() {
                format!("workflow `{name}` não existe e nenhum está disponível")
            } else {
                format!(
                    "workflow `{name}` não existe. Disponíveis: {}",
                    names.join(", ")
                )
            }));
        };

        if let Some(agent) = workflow.agent.as_deref() {
            let mode = match agent {
                "execution" => Some(tupi_kernel::AgentMode::Execution),
                "sdd" => Some(tupi_kernel::AgentMode::Sdd),
                _ => {
                    self.events.publish(Event::Notice {
                        message: format!(
                            "workflow `{}`: agente `{agent}` desconhecido; mantendo o modo atual",
                            workflow.name
                        ),
                    });
                    None
                }
            };
            if let Some(mode) = mode {
                if matches!(self.apply_mode(mode)?, CommandOutcome::Noop) {
                    return Ok(CommandOutcome::Noop);
                }
            }
        }
        self.send_message(workflow.invocation(extra))
    }

    /// Teto de tokens por resposta do modelo. Zero deixa o padrão do provedor.
    pub fn with_max_tokens(mut self: Arc<Self>, max_tokens: usize) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .max_tokens = max_tokens;
        self
    }

    /// Ajusta o limite de passos de tool call por turno.
    pub fn with_max_tool_steps(mut self: Arc<Self>, max_tool_steps: usize) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .max_tool_steps = max_tool_steps;
        self
    }

    /// Teto de tokens estimados do contexto enviado ao modelo. Zero desliga a
    /// poda e volta a mandar o histórico inteiro.
    pub fn with_context_budget(mut self: Arc<Self>, context_budget: usize) -> Arc<Self> {
        let app = Arc::get_mut(&mut self).expect("App recém-criado");
        app.context_budget = AtomicUsize::new(context_budget);
        Arc::make_mut(&mut app.context_profile).base.budget = context_budget;
        self.apply_context();
        self
    }

    /// Default global e janelas por modelo, tipicamente vindos de
    /// `configs/context.ron` + `ai.project.json`.
    pub fn with_context_profile(
        mut self: Arc<Self>,
        profile: context::ContextProfile,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .context_profile = Arc::new(profile);
        self.apply_context();
        self
    }

    /// Grava nos atomics os tetos efetivos do modelo/provider atual.
    pub fn apply_context(&self) {
        let provider = self.provider_id.lock().unwrap().clone();
        let model = self.model.lock().unwrap().clone();
        self.apply_context_for(&provider, &model);
        // Completa o `ai.project.json` com a janela do modelo em uso. Sem
        // gancho (testes) é no-op; o erro morre no closure do chamador.
        if let Some(record) = self.model_recorder.as_deref() {
            record(&provider, &model);
        }
    }

    fn apply_context_for(&self, provider: &str, model: &str) {
        let limits = self.context_profile.resolve(provider, model);

        self.context_budget.store(limits.budget, Ordering::SeqCst);
        self.context_target.store(limits.target, Ordering::SeqCst);
        self.context_recent_results
            .store(limits.recent_results, Ordering::SeqCst);
    }

    pub fn with_telemetry(
        mut self: Arc<Self>,
        telemetry: crate::telemetry::Telemetry,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("App recém-criado").telemetry = telemetry;
        self
    }

    /// Teto alvo depois do corte amortizado. Zero usa 2/5 do teto.
    pub fn with_context_target(mut self: Arc<Self>, context_target: usize) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .context_target = AtomicUsize::new(context_target);
        self
    }

    /// Quantos resultados de tool recentes a poda mantém inteiros.
    pub fn with_context_recent_results(mut self: Arc<Self>, recent: usize) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .context_recent_results = AtomicUsize::new(recent);
        self
    }

    pub fn session(&self) -> Session {
        self.session.snapshot()
    }

    fn list_sessions_command(&self) -> Result<CommandOutcome, CommandError> {
        let Some(archive) = self.session_archive.lock().unwrap().clone() else {
            return Ok(CommandOutcome::SessionsList {
                items: Vec::new(),
                ids: Vec::new(),
            });
        };
        let now = crate::sessions::now_unix();
        let summaries = archive.list().map_err(CommandError::Internal)?;
        let mut items = Vec::with_capacity(summaries.len());
        let mut ids = Vec::with_capacity(summaries.len());
        for summary in summaries {
            items.push(format!(
                "{} · {} msgs · {}",
                summary.title,
                summary.message_count,
                crate::sessions::relative_time(now, summary.updated_at)
            ));
            ids.push(summary.id);
        }
        Ok(CommandOutcome::SessionsList { items, ids })
    }

    fn resume_session_command(&self, id: &str) -> Result<CommandOutcome, CommandError> {
        let id = id.trim().to_string();
        if id.is_empty() {
            return Err(CommandError::Internal("uso: /sessions".to_string()));
        }
        if self.active.load(Ordering::SeqCst) != 0 {
            return Err(CommandError::Busy);
        }
        let archive = self
            .session_archive
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| CommandError::Internal("sessões indisponíveis".to_string()))?;
        let stored = archive
            .load(&id)
            .map_err(CommandError::Internal)?
            .ok_or_else(|| CommandError::Internal(format!("sessão `{id}` não existe")))?;
        let lock = archive.lock(&id).map_err(CommandError::Internal)?;
        let crate::sessions::StoredSession {
            meta,
            messages,
            transcript,
        } = stored;
        let title = meta.title.clone();
        let mode = meta.mode;
        self.session
            .resume(&id, messages, meta, lock)
            .map_err(CommandError::Internal)?;
        self.mode.store(mode.as_u8(), Ordering::SeqCst);
        self.sdd_flow_started
            .store(mode == tupi_kernel::AgentMode::Sdd, Ordering::SeqCst);
        self.memory.new_session();
        self.events.publish(Event::ModeChanged { mode });
        Ok(CommandOutcome::SessionResumed {
            id,
            title,
            mode,
            entries: transcript,
        })
    }

    fn delete_session_command(&self, id: &str) -> Result<CommandOutcome, CommandError> {
        let id = id.trim().to_string();
        let archive = self
            .session_archive
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| CommandError::Internal("sessões indisponíveis".to_string()))?;
        if self.session.current_id().as_deref() == Some(id.as_str()) {
            return Err(CommandError::Internal(
                "não é possível apagar a sessão aberta".to_string(),
            ));
        }
        let found = archive.delete(&id).map_err(CommandError::Internal)?;
        Ok(CommandOutcome::SessionDeleted { id, found })
    }
    pub fn provider(&self) -> Result<std::sync::Arc<dyn tupi_kernel::Provider>, CommandError> {
        self.selected_request_target().map(|(provider, _)| provider)
    }

    pub fn selected_request_target(
        &self,
    ) -> Result<(Arc<dyn tupi_kernel::Provider>, String), CommandError> {
        let id = self.provider_id.lock().unwrap().clone();
        let model = self.model.lock().unwrap().clone();
        self.registry.ensure_model_allowed(&id, &model)?;
        if let Some(provider) = self.registry.get(&id) {
            return Ok((provider, model));
        }
        Self::sync_connected_providers(&self.registry, self.store.as_ref());
        self.registry
            .get(&id)
            .map(|provider| (provider, model))
            .ok_or_else(|| CommandError::Internal(format!("provedor '{}' não registrado", id)))
    }

    fn set_model(&self, model: String) -> Result<CommandOutcome, CommandError> {
        if self.active.load(Ordering::SeqCst) != 0 {
            return Err(CommandError::Busy);
        }

        let (provider, requested_model) = match model.split_once('/') {
            Some((provider, model)) => (provider.to_owned(), model),
            None => (self.provider_id.lock().unwrap().clone(), model.as_str()),
        };
        if provider == tupi_providers::local::PROVIDER_ID
            && tupi_providers::local::parse_model(requested_model).is_none()
        {
            return Err(CommandError::Internal(format!(
                "modelo local desconhecido: {requested_model}; escolha no /models"
            )));
        }
        self.registry.ensure_model_allowed(&provider, requested_model)?;

        if let Some((prov, m)) = model.split_once('/') {
            if self.registry.get(prov).is_none() {
                return Err(CommandError::Internal(format!(
                    "provedor '{prov}' não registrado"
                )));
            }
            *self.provider_id.lock().unwrap() = prov.to_string();
            *self.model.lock().unwrap() = m.to_string();
        } else {
            *self.model.lock().unwrap() = model.clone();
        }

        if let Some(store) = self.store.as_ref() {
            let prov = self.provider_id.lock().unwrap().clone();
            let m = self.model.lock().unwrap().clone();
            if let Err(error) = Self::save_selected_model(store, &prov, &m) {
                tracing::warn!(%error, "falha ao salvar modelo selecionado no redb");
            }
        }

        // O novo modelo pode declarar outra janela de contexto em
        // ai.project.json: recalcula a poda e avisa a TUI sem novo turno.
        self.apply_context();
        self.events.publish(Event::ContextBudget {
            budget: self.context_budget.load(Ordering::SeqCst) as u64,
        });

        Ok(CommandOutcome::ModelChanged { model })
    }

    fn send_message(&self, text: String) -> Result<CommandOutcome, CommandError> {
        if self
            .active
            .compare_exchange(0, u64::MAX, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(CommandError::Busy);
        }

        let (provider, model) = match self.selected_request_target() {
            Ok(target) => target,
            Err(error) => {
                self.active.store(0, Ordering::SeqCst);
                return Err(error);
            }
        };

        self.persist_error_reported.store(false, Ordering::SeqCst);
        let request_id = self.next_request.fetch_add(1, Ordering::SeqCst);
        self.active.store(request_id, Ordering::SeqCst);
        if self.mode() == tupi_kernel::AgentMode::Sdd {
            self.sdd_flow_started.store(true, Ordering::SeqCst);
        }

        let provider_id = provider.id().to_owned();
        let tools = self.tools.clone();
        let subagents = self.subagents.clone();
        let base_prefix = self.prefix.clone();
        let mode_cell = Arc::clone(&self.mode);
        let thinking_cell = Arc::clone(&self.thinking);
        let sdd_flow_started = Arc::clone(&self.sdd_flow_started);
        let sdd_store = self.sdd_store.clone();
        let sdd_repo_key = self.repo_key.clone();
        let show_prompts = self.show_prompts.load(Ordering::SeqCst);
        let max_tool_steps = self.max_tool_steps;
        let cuda_window = if provider_id == tupi_providers::local::PROVIDER_ID {
            tupi_providers::local::cuda_chat_window()
        } else {
            None
        };
        let (context_budget, context_target, max_tokens) = turn_token_limits(
            self.context_budget.load(Ordering::SeqCst),
            self.context_target.load(Ordering::SeqCst),
            self.max_tokens,
            cuda_window,
        );
        let context_recent_results = self.context_recent_results.load(Ordering::SeqCst);
        let token_scale = Arc::clone(&self.token_scale);
        // Virada de turno: a única janela em que a escala pode subir. Dentro do
        // laço de passos ela só desce, então o relaxamento acontece aqui, antes
        // do primeiro request do turno.
        token_scale.store(
            next_scale_at_turn_boundary(token_scale.load(Ordering::SeqCst)),
            Ordering::SeqCst,
        );
        let telemetry = self.telemetry.clone();
        let turn_started_at = std::time::Instant::now();

        if telemetry.is_enabled() {
            let history = self.session.messages();
            let estimate = history
                .iter()
                .map(tupi_domain::tokens::estimate_message)
                .sum::<usize>();
            telemetry.record(crate::telemetry::TelemetryEvent::TurnStarted(
                crate::telemetry::TurnStarted {
                    request: request_id,
                    text_chars: text.chars().count(),
                    text: text.clone(),
                    model: model.clone(),
                    history_messages: history.len(),
                    history_estimate: estimate,
                    context_budget,
                },
            ));
        }

        let last_user_message = text.clone();
        let debug_dir = self.debug_dir.clone();
        if let Err(error) =
            self.session
                .record_user(text.clone(), self.mode(), &provider_id, &model)
        {
            tracing::warn!(%error, "falha ao gravar a sessão");
            if !self.persist_error_reported.swap(true, Ordering::SeqCst) {
                self.events.publish(Event::Notice {
                    message: format!("sessão não gravada: {error}"),
                });
            }
        }

        let partial = Arc::new(Mutex::new(String::new()));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(tokio::sync::Notify::new());
        let in_flight_count = Arc::new(AtomicUsize::new(0));
        let events = self.events.clone();
        let session = Arc::clone(&self.session);
        let active = Arc::clone(&self.active);
        let current = Arc::clone(&self.current);
        let pending = Arc::clone(&self.pending);
        let task_partial = Arc::clone(&partial);
        let task_cancel = Arc::clone(&cancel_flag);
        let task_in_flight = Arc::clone(&in_flight);
        let task_in_flight_count = Arc::clone(&in_flight_count);
        let memory = Arc::clone(&self.memory);
        let provider_for_memory = Arc::clone(&provider);

        let task = tokio::spawn(async move {
            let mut failure = None;
            let memory_block = memory
                .begin_turn(
                    provider_for_memory.as_ref(),
                    &model,
                    &last_user_message,
                    &task_cancel,
                )
                .await;
            if let Some(block) = &memory_block {
                events.publish(Event::Memory {
                    text: block.summary(),
                    after: false,
                });
            }
            let memory_tokens = memory_block
                .as_ref()
                .map(|block| tupi_domain::tokens::estimate_tokens(&block.text))
                .unwrap_or(0);
            // Manifesto do que já veio antes deste turno: lista compacta no
            // prefixo, montada uma vez para o prefixo não mudar a cada passo
            // (o cache do provedor depende de prefixo estável).
            let manifest = tupi_domain::context::turn_manifest(&session.messages());
            let manifest_tokens = if manifest.is_empty() {
                0
            } else {
                tupi_domain::tokens::estimate_message(&Message::new(Role::System, manifest.clone()))
            };
            let mut tool_log: Vec<String> = Vec::new();
            let mut stated: Vec<String> = memory_block
                .as_ref()
                .map(|block| block.fact_texts.clone())
                .unwrap_or_default();
            let mut final_text = String::new();
            let mut failure_kind: Option<&'static str> = None;
            let mut failure_http: Option<u16> = None;
            let mut step = 0;
            let mut tool_calls_count = 0usize;
            let mut truncation_retries = 0usize;
            let mut prompt_tokens = None;
            let mut cached_tokens = None;
            let mut completion_tokens = None;
            let warn_at = max_tool_steps.saturating_mul(3) / 5;

            while step < max_tool_steps {
                step += 1;
                let final_step = step >= max_tool_steps;
                let remaining = max_tool_steps.saturating_sub(step);
                task_partial.lock().unwrap().clear();
                let current_mode =
                    tupi_kernel::AgentMode::from_u8(mode_cell.load(Ordering::SeqCst));
                let specs = tools.specs_for_mode(current_mode);
                let tool_tokens = tool_spec_tokens(&specs);
                let mut prefix = crate::sdd::compose_prefix(&base_prefix, current_mode);
                if let Some(delegates) = &subagents {
                    prefix.push_str("\n\n");
                    prefix.push_str(&delegates.section(current_mode));
                }
                let prefix_tokens = if prefix.is_empty() {
                    0
                } else {
                    tupi_domain::tokens::estimate_message(&Message::new(
                        Role::System,
                        prefix.clone(),
                    ))
                };
                let mut closed_sdd = false;
                let mut sdd_execute_terminal = false;
                let mut sdd_execute_failure: Option<String> = None;

                let warning_message = if step >= warn_at.max(1) {
                    let warning = if final_step {
                        "Freio de passos: última chamada, sem tools. Responda agora, em texto, com o que já foi descoberto. Se faltar dado essencial, diga o que falta.".to_string()
                    } else {
                        format!(
                            "Freio de passos: restam {remaining} de {max_tool_steps} chamadas. Pare de explorar e comece a responder. Só chame tool se for indispensável."
                        )
                    };
                    Some(Message::new(Role::System, warning))
                } else {
                    None
                };
                let warning_tokens = warning_message
                    .as_ref()
                    .map(tupi_domain::tokens::estimate_message)
                    .unwrap_or(0);

                // Poda amortizada: corta fundo quando estoura o teto, para que o
                // prefixo cacheado do provedor sobreviva aos próximos passos.
                // O orçamento é encolhido pela escala observada: se o provider
                // cobrou mais do que estimamos, planejamos com menos espaço.
                let request_tool_tokens = if final_step { 0 } else { tool_tokens };
                let fixed_tokens = StepFixedTokens {
                    tool_schema: request_tool_tokens,
                    memory: memory_tokens,
                    manifest: manifest_tokens,
                    prefix: prefix_tokens,
                    warning: warning_tokens,
                }
                .total();
                let scale = token_scale.load(Ordering::SeqCst);
                let planned = plan_context(
                    &session.messages(),
                    scaled_budget(context_budget, scale),
                    scaled_budget(context_target, scale),
                    context_recent_results,
                    fixed_tokens,
                );
                let trimmed = planned.trimmed();
                // Dedup também reescreve o histórico, mas não é corte: o corpo
                // do resultado idêntico continua no contexto. Só corte publica
                // evento, senão a UI anuncia uma poda que não houve.
                let cut = planned.cut();
                let omitted_units = planned.omitted_units;
                let shrunk_results = planned.shrunk_results;
                if trimmed {
                    session.replace_messages(planned.messages.clone());
                }

                let mut messages = Vec::new();
                if !prefix.is_empty() {
                    messages.push(Message::new(Role::System, prefix.clone()));
                }
                if let Some(block) = &memory_block {
                    messages.push(Message::new(Role::System, block.text.clone()));
                }
                if !manifest.is_empty() {
                    messages.push(Message::new(Role::System, manifest.clone()));
                }
                messages.extend(planned.messages);
                if let Some(warning) = warning_message {
                    messages.push(warning);
                }

                // A estimativa é do que sai no request, não do que o plano
                // pretendia: prefixo, aviso de freio e chamadas entram aqui.
                let prompt_estimate = messages
                    .iter()
                    .map(tupi_domain::tokens::estimate_message)
                    .sum::<usize>()
                    .saturating_add(request_tool_tokens);
                if cut {
                    events.publish(Event::ContextTrimmed {
                        request_id,
                        estimate: prompt_estimate,
                        omitted_units,
                        shrunk_results,
                    });
                    if telemetry.is_enabled() {
                        telemetry.record(crate::telemetry::TelemetryEvent::ContextTrimmed(
                            crate::telemetry::ContextTrimmed {
                                request: request_id,
                                step,
                                estimate: prompt_estimate,
                                omitted_units,
                                shrunk_results,
                            },
                        ));
                    }
                }
                // O nível é lido do atômico a cada passo: `/effort` no meio do
                // turno vale do próximo request em diante, sem mexer no que já
                // saiu.
                let thinking = crate::thinking::from_code(thinking_cell.load(Ordering::SeqCst));
                let request = ChatRequest::new(model.clone(), messages)
                    .with_tools(if final_step {
                        Vec::new()
                    } else {
                        specs.clone()
                    })
                    .with_max_tokens(max_tokens)
                    .with_thinking(thinking);

                if show_prompts {
                    events.publish(Event::PromptMessages {
                        request_id,
                        body: crate::debug::render_prompt(&request),
                    });
                }

                if telemetry.is_enabled() {
                    let body = crate::debug::render_prompt(&request);
                    let clipped = crate::telemetry::prompt_body(&body);
                    telemetry.record(crate::telemetry::TelemetryEvent::PromptSent(
                        crate::telemetry::PromptSent {
                            request: request_id,
                            step,
                            model: model.clone(),
                            body: clipped.text,
                            body_hash: crate::telemetry::text_hash(&body),
                            body_chars: clipped.chars,
                            body_bytes: clipped.bytes,
                            truncated: clipped.truncated,
                            body_omitted: clipped.omitted,
                            estimate_tokens: prompt_estimate,
                            estimate_scaled: scaled_estimate(prompt_estimate, scale),
                            messages: request.messages.len(),
                            tools: request.tools.len(),
                            tool_names: request
                                .tools
                                .iter()
                                .map(|spec| spec.name.clone())
                                .collect(),
                        },
                    ));
                }

                let mut streamed_text = String::new();
                let mut streamed_reasoning = String::new();
                let mut calls = Vec::new();
                let mut stream_failed = false;
                let provider_started = std::time::Instant::now();
                let mut first_token_at: Option<std::time::Instant> = None;
                let mut delta_count = 0usize;
                let mut delta_chars = 0usize;
                let mut step_prompt_tokens = None;
                let mut step_cached_tokens = None;
                let mut step_completion_tokens = None;
                let mut step_tool_names: Vec<String> = Vec::new();
                let mut finish_reason: Option<String> = None;

                match provider.stream_chat(request).await {
                    Err(error) => {
                        failure_kind = Some(crate::telemetry::provider_error_kind(&error));
                        failure_http = crate::telemetry::provider_http_status(&error);
                        failure = Some(error.to_string());
                    }
                    Ok(mut stream) => {
                        while let Some(item) = stream.next().await {
                            match item {
                                Ok(event) => {
                                    if telemetry.is_enabled() && first_token_at.is_none() {
                                        first_token_at = Some(std::time::Instant::now());
                                    }
                                    match event {
                                        ProviderEvent::Started => {}
                                        ProviderEvent::Finished(reason) => {
                                            finish_reason = Some(reason);
                                        }
                                        ProviderEvent::Text(text) => {
                                            if telemetry.is_enabled() {
                                                delta_count += 1;
                                                delta_chars += text.chars().count();
                                            }
                                            streamed_text.push_str(&text);
                                            task_partial.lock().unwrap().push_str(&text);
                                            events.publish(Event::Token { request_id, text });
                                        }
                                        ProviderEvent::Reasoning(text) => {
                                            streamed_reasoning.push_str(&text);
                                        }
                                        ProviderEvent::Notice(text) => {
                                            events.publish(Event::Notice { message: text });
                                        }
                                        ProviderEvent::ToolCalls(tool_calls) => {
                                            if telemetry.is_enabled() {
                                                step_tool_names = tool_calls
                                                    .iter()
                                                    .map(|call| call.name.clone())
                                                    .collect();
                                            }
                                            calls = tool_calls;
                                        }
                                        ProviderEvent::Usage {
                                            prompt_tokens: prompt,
                                            cached_tokens: cached,
                                            completion_tokens: completion,
                                        } => {
                                            step_prompt_tokens =
                                                add_tokens(step_prompt_tokens, prompt);
                                            step_cached_tokens =
                                                add_tokens(step_cached_tokens, cached);
                                            step_completion_tokens =
                                                add_tokens(step_completion_tokens, completion);
                                            prompt_tokens = add_tokens(prompt_tokens, prompt);
                                            cached_tokens = add_tokens(cached_tokens, cached);
                                            completion_tokens =
                                                add_tokens(completion_tokens, completion);
                                        }
                                    }
                                }
                                Err(error) => {
                                    failure_kind =
                                        Some(crate::telemetry::provider_error_kind(&error));
                                    failure_http = crate::telemetry::provider_http_status(&error);
                                    failure = Some(error.to_string());
                                    stream_failed = true;
                                    break;
                                }
                            }
                        }
                    }
                }

                if let Some(dir) = &debug_dir {
                    if let Some(payload) = provider.last_payload() {
                        crate::debug::write_last_prompt(dir, &last_user_message, &payload);
                    }
                }

                if let Some(charged) = step_prompt_tokens {
                    let observed = observed_scale(prompt_estimate, charged);
                    let current = token_scale.load(Ordering::SeqCst);
                    // Dentro do turno a escala só desce; subir daqui invalidaria
                    // o prefixo cacheado a cada passo.
                    token_scale.store(next_scale_in_turn(current, observed), Ordering::SeqCst);
                    events.publish(Event::ContextUpdated {
                        request_id,
                        tokens: charged.saturating_add(step_completion_tokens.unwrap_or(0)),
                        budget: context_budget as u64,
                    });
                }

                if telemetry.is_enabled() {
                    telemetry.record(crate::telemetry::TelemetryEvent::ProviderResponse(
                        crate::telemetry::ProviderResponse {
                            request: request_id,
                            step,
                            estimate_tokens: prompt_estimate,
                            estimate_scaled: scaled_estimate(prompt_estimate, scale),
                            scale_ppm: scale,
                            duration_us: crate::telemetry::micros(provider_started.elapsed()),
                            first_token_us: first_token_at.map(|first| {
                                crate::telemetry::micros(first.duration_since(provider_started))
                            }),
                            delta_count,
                            delta_chars,
                            tool_calls: calls.len(),
                            tool_call_names: step_tool_names,
                            prompt_tokens: step_prompt_tokens,
                            cached_tokens: step_cached_tokens,
                            completion_tokens: step_completion_tokens,
                            finish_reason: finish_reason.clone(),
                            ok: failure.is_none(),
                            error: failure.clone(),
                            error_kind: failure_kind.map(|kind| kind.to_string()),
                            http_status: failure_http,
                        },
                    ));
                }

                if !streamed_text.is_empty() {
                    final_text = streamed_text.clone();
                }

                // Provedor cortou a resposta no teto de tokens. As tool calls
                // que vieram junto podem estar incompletas (JSON truncado),
                // então nada desta chamada roda: registra o corte, descarta as
                // calls e pede a reemissão. Sem isso um `patch` cortado ao
                // meio vira "argumento inválido" ou, pior, uma edição parcial.
                let truncated = matches!(
                    finish_reason.as_deref(),
                    Some("length") | Some("max_tokens")
                );
                if truncated && !stream_failed && failure.is_none() {
                    if !streamed_text.is_empty() {
                        let _ = session.record_message(
                            Message::assistant(streamed_text).with_reasoning(streamed_reasoning),
                        );
                    }
                    truncation_retries += 1;
                    events.publish(Event::Notice {
                        message: format!(
                            "resposta cortada no limite de {max_tokens} tokens — nada desta chamada foi executado ({truncation_retries}/{})",
                            MAX_TRUNCATION_RETRIES + 1
                        ),
                    });
                    if truncation_retries <= MAX_TRUNCATION_RETRIES && !final_step {
                        let _ = session.record_message(Message::new(
                            Role::System,
                            format!(
                                "A resposta anterior foi cortada pelo limite de {max_tokens} tokens antes de terminar. Nada dela foi executado. Não repita a mesma resposta: reemita-a cabendo no teto — um arquivo por chamada e, se o conteúdo for grande, crie um esqueleto pequeno e complete com edições em passos menores."
                            ),
                        ));
                        continue;
                    }
                    // Esgotou as reemissões (ou o turno acabou no último passo):
                    // encerrar com `break` sem falha deixava o usuário com um
                    // aviso passageiro e nenhuma resposta — parecia que o turno
                    // tinha terminado bem. A falha nomeia a causa e a saída.
                    close_unanswered(
                        &session,
                        &pending,
                        "resposta truncada: chamada não executada",
                    );
                    failure = Some(format!(
                        "resposta cortada no limite de {max_tokens} tokens em {truncation_retries} tentativa(s) — nada foi executado. Aumente `max_tokens` em configs/token.ron ou peça a tarefa em partes menores."
                    ));
                    break;
                }

                if final_step {
                    if !streamed_text.is_empty() {
                        let _ = session.record_message(
                            Message::assistant(streamed_text).with_reasoning(streamed_reasoning),
                        );
                    }
                } else if !streamed_text.is_empty() || !calls.is_empty() {
                    let _ = session.record_message(
                        Message::assistant_with_calls(streamed_text, calls.clone())
                            .with_reasoning(streamed_reasoning),
                    );
                    *pending.lock().unwrap() = calls.clone();
                }

                if stream_failed || failure.is_some() {
                    close_unanswered(
                        &session,
                        &pending,
                        "turno interrompido: chamada não executada",
                    );
                    break;
                }
                if final_step || calls.is_empty() {
                    break;
                }

                // Calls read-only vizinhas rodam juntas: a regra é a do
                // `pipeline` (mutante serializa, leitura paraleliza). O lote é
                // executado antes do laço, mas os resultados são consumidos na
                // ordem declarada, que é contrato histórico.
                let mut prefetched: std::collections::HashMap<
                    String,
                    (String, bool, std::time::Duration),
                > = std::collections::HashMap::new();
                for (call_index, call) in calls.iter().cloned().enumerate() {
                    if active.load(Ordering::SeqCst) != request_id {
                        break;
                    }
                    use futures_util::StreamExt as _;
                    let starts_group = crate::tool_batch::call_is_parallel(&tools, &call, current_mode)
                        && (call_index == 0 || !crate::tool_batch::call_is_parallel(&tools, &calls[call_index - 1], current_mode));
                    if starts_group {
                        let end = (call_index..calls.len())
                            .find(|&index| !crate::tool_batch::call_is_parallel(&tools, &calls[index], current_mode))
                            .unwrap_or(calls.len());
                        let batch: Vec<ToolCall> = if end - call_index >= 2 { calls[call_index..end].to_vec() } else { Vec::new() };
                        let results: Vec<(usize, String, bool, std::time::Duration)> =
                            futures_util::stream::iter(batch.iter().cloned().enumerate().map(
                                |(offset, call)| {
                                    let cancel = Arc::clone(&task_cancel);
                                    let in_flight = Arc::clone(&task_in_flight);
                                    let count = Arc::clone(&task_in_flight_count);
                                    let tools = &tools;
                                    async move {
                                        let started = std::time::Instant::now();
                                        let result =
                                            run_tool(tools, &call, &cancel, &in_flight, &count)
                                                .await;
                                        let duration = started.elapsed();
                                        match result {
                                            Ok(content) => (offset, content, true, duration),
                                            Err(error) => (offset, error, false, duration),
                                        }
                                    }
                                },
                            ))
                            .buffer_unordered(crate::pipeline::MAX_PARALLEL)
                            .collect()
                            .await;
                        let mut slots: Vec<Option<(String, bool, std::time::Duration)>> =
                            vec![None; batch.len()];
                        for (offset, content, ok, duration) in results {
                            slots[offset] = Some((content, ok, duration));
                        }
                        for (call, slot) in batch.iter().zip(slots) {
                            if let Some(result) = slot {
                                prefetched.insert(call.id.clone(), result);
                            }
                        }
                    }

                    tool_log.push(format!(
                        "{}({})",
                        call.name,
                        crate::telemetry::clip(&call.arguments).text
                    ));
                    tool_calls_count += 1;
                    let summary = describe_call(&tools, &call);
                    events.publish(Event::ToolStarted {
                        request_id,
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                        summary: summary.clone(),
                    });

                    if telemetry.is_enabled() {
                        let arguments = crate::telemetry::clip(&call.arguments);
                        telemetry.record(crate::telemetry::TelemetryEvent::ToolStarted(
                            crate::telemetry::ToolStarted {
                                request: request_id,
                                call: call.id.clone(),
                                name: call.name.clone(),
                                arguments: arguments.text,
                                arguments_chars: arguments.chars,
                                arguments_bytes: arguments.bytes,
                                truncated: arguments.truncated,
                                summary: summary.clone(),
                            },
                        ));
                    }

                    let tool_started = std::time::Instant::now();
                    let blocked = tools
                        .get(&call.name)
                        .is_some_and(|t| !t.mode_mask().contains(current_mode));
                    let prefetched_call = prefetched.remove(&call.id);
                    let (mut content, ok) = if let Some((content, ok, _)) = prefetched_call.clone()
                    {
                        (content, ok)
                    } else if subagents.is_some() && !specs.iter().any(|spec| spec.name == call.name) {
                        (format!(
                            "Tool `{}` indisponível neste modo. Delegue leitura ou escrita via `delegate`.",
                            call.name,
                        ), false)
                    } else if blocked {
                        (crate::sdd::mode_block_message(&call.name, current_mode), false)
                    } else {
                        match if call.name == tupi_kernel::pipeline::PIPELINE_TOOL {
                            crate::pipeline::execute(
                                &tools,
                                &events,
                                request_id,
                                &call,
                                &telemetry,
                                &task_cancel,
                                &task_in_flight,
                                &task_in_flight_count,
                            )
                            .await
                        } else {
                            run_tool(
                                &tools,
                                &call,
                                &task_cancel,
                                &task_in_flight,
                                &task_in_flight_count,
                            )
                            .await
                        } {
                            Ok(result) => (result, true),
                            Err(error) => (error, false),
                        }
                    };
                    let sdd_action = if ok && call.name == "sdd" {
                        serde_json::from_str::<serde_json::Value>(&call.arguments)
                            .ok()
                            .and_then(|value| {
                                value
                                    .get("action")
                                    .and_then(|action| action.as_str())
                                    .map(str::to_string)
                            })
                    } else {
                        None
                    };
                    if sdd_action.as_deref() == Some("close") {
                        closed_sdd = true;
                    }
                    if sdd_action.as_deref() == Some("execute")
                        && let (Some(store_ref), Some(rk)) = (&sdd_store, &sdd_repo_key)
                        && let Some(slug) =
                            serde_json::from_str::<serde_json::Value>(&call.arguments)
                                .ok()
                                .and_then(|value| {
                                    value
                                        .get("slug")
                                        .and_then(|slug| slug.as_str())
                                        .map(str::to_string)
                                })
                                .or_else(|| store_ref.active_slug(rk).ok().flatten())
                        && let Ok(Some(plan)) = store_ref.load(rk, &slug)
                        && matches!(
                            plan.status,
                            tupi_tools::sdd::SddPlanStatus::Completed
                                | tupi_tools::sdd::SddPlanStatus::Failed
                        )
                    {
                        sdd_execute_terminal = true;
                        if plan.status == tupi_tools::sdd::SddPlanStatus::Failed {
                            sdd_execute_failure = Some(
                                content
                                    .lines()
                                    .find(|line| line.starts_with("execução SDD falhou:"))
                                    .map(str::to_string)
                                    .unwrap_or_else(|| "execução SDD falhou".to_string()),
                            );
                        }
                    }
                    let tool_summary = summarize(&content);
                    if ok
                        && let Some(block) = memory
                            .recall_for_tool(
                                provider_for_memory.as_ref(),
                                &model,
                                &call.name,
                                &call.arguments,
                                &task_cancel,
                            )
                            .await
                    {
                        events.publish(Event::Memory {
                            text: block.summary(),
                            after: false,
                        });
                        content = format!("{}\n\n{content}", block.text);
                        stated.extend(block.fact_texts);
                    }
                    let duration = prefetched_call
                        .map(|(_, _, duration)| duration)
                        .unwrap_or_else(|| tool_started.elapsed());
                    let summary = tool_summary;

                    events.publish(Event::ToolFinished {
                        request_id,
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        ok,
                        summary: summary.clone(),
                        detail: tupi_domain::tool_detail_excerpt(&content),
                        duration_us: crate::telemetry::micros(duration).max(1),
                    });

                    if telemetry.is_enabled() {
                        let clipped = crate::telemetry::clip(&content);
                        let (result, error) = if ok {
                            (Some(clipped.text), None)
                        } else {
                            (None, Some(clipped.text))
                        };
                        telemetry.record(crate::telemetry::TelemetryEvent::ToolFinished(
                            crate::telemetry::ToolFinished {
                                request: request_id,
                                call: call.id.clone(),
                                name: call.name.clone(),
                                duration_us: crate::telemetry::micros(duration),
                                ok,
                                result,
                                result_chars: clipped.chars,
                                result_bytes: clipped.bytes,
                                truncated: clipped.truncated,
                                summary: summary.clone(),
                                error,
                            },
                        ));
                    }

                    // O resultado e a baixa no pending são atômicos sob o mesmo
                    // lock que o cancel usa: nenhuma call recebe dois resultados.
                    let mut pending_calls = pending.lock().unwrap();
                    let tool_content_summary = crate::app::summarize(&content);
                    let _ = session.record_tool(
                        Message::tool(call.id.clone(), content),
                        &call,
                        &tool_content_summary,
                        ok,
                        duration,
                    );
                    pending_calls.retain(|pending| pending.id != call.id);
                    drop(pending_calls);
                    if sdd_execute_terminal {
                        close_unanswered(
                            &session,
                            &pending,
                            "turno encerrado: execução SDD terminou",
                        );
                        break;
                    }
                }
                pending.lock().unwrap().clear();
                if closed_sdd {
                    sdd_flow_started.store(false, Ordering::SeqCst);
                    mode_cell.store(tupi_kernel::AgentMode::Execution.as_u8(), Ordering::SeqCst);
                    events.publish(Event::ModeChanged {
                        mode: tupi_kernel::AgentMode::Execution,
                    });
                    events.publish(Event::Notice {
                        message: "SDD fechado — modo execução".to_string(),
                    });
                    if let (Some(store_ref), Some(rk)) = (&sdd_store, &sdd_repo_key)
                        && let Ok(Some(slug)) = store_ref.active_slug(rk)
                        && let Ok(Some(plan)) = store_ref.load(rk, &slug)
                        && matches!(
                            plan.status,
                            tupi_tools::sdd::SddPlanStatus::Closed
                                | tupi_tools::sdd::SddPlanStatus::Completed
                                | tupi_tools::sdd::SddPlanStatus::Failed
                        )
                    {
                        let handoff =
                            vec![Message::user(crate::sdd::format_execution_handoff(&plan))];
                        let _ = session.record_checkpoint(handoff.clone());
                        session.replace_messages(handoff);
                    }
                }
                if sdd_execute_terminal {
                    let message = match &sdd_execute_failure {
                        Some(failure_line) => {
                            failure = Some(failure_line.clone());
                            "execução SDD falhou — turno encerrado"
                        }
                        None => "SDD executado — turno encerrado",
                    };
                    events.publish(Event::Notice {
                        message: message.to_string(),
                    });
                    break;
                }
            }

            if !tool_log.is_empty() {
                let evidence = crate::memory::Evidence {
                    user: last_user_message.clone(),
                    assistant: final_text.clone(),
                    tools: tool_log.clone(),
                    injected: stated.clone(),
                };
                let memory = Arc::clone(&memory);
                let provider = Arc::clone(&provider_for_memory);
                let model = model.clone();
                let events = events.clone();
                let cancel = Arc::clone(&task_cancel);
                tokio::spawn(async move {
                    if let Some(outcome) = memory
                        .feed(provider.as_ref(), &model, &evidence, &cancel)
                        .await
                        && outcome.added > 0
                    {
                        events.publish(Event::Memory {
                            text: outcome.summary(),
                            after: true,
                        });
                    }
                });
            }

            let mut slot = current.lock().unwrap();
            if slot.as_ref().map(|handle| handle.request_id) == Some(request_id) {
                *slot = None;
            }
            drop(slot);

            let _ = session.touch(tupi_kernel::AgentMode::from_u8(
                mode_cell.load(Ordering::SeqCst),
            ));

            let cancelled = active.load(Ordering::SeqCst) != request_id;

            // A TUI pode enfileirar e disparar o próximo turno assim que vê
            // o evento: liberar antes do publish evita um Busy espúrio.
            active.store(0, Ordering::SeqCst);

            match failure.clone() {
                Some(message) => {
                    events.publish(Event::StreamFailed {
                        request_id,
                        message,
                    });
                }
                None => {
                    events.publish(Event::StreamFinished {
                        request_id,
                        prompt_tokens,
                        cached_tokens,
                        completion_tokens,
                    });
                }
            }

            if telemetry.is_enabled() {
                telemetry.record(crate::telemetry::TelemetryEvent::TurnFinished(
                    crate::telemetry::TurnFinished {
                        request: request_id,
                        duration_us: crate::telemetry::micros(turn_started_at.elapsed()),
                        ok: failure.is_none(),
                        cancelled,
                        steps: step,
                        tool_calls: tool_calls_count,
                        total_prompt_tokens: prompt_tokens,
                        total_cached_tokens: cached_tokens,
                        total_completion_tokens: completion_tokens,
                        error: failure.clone(),
                        error_kind: failure_kind.map(|kind| kind.to_string()),
                    },
                ));
            }
        });

        *self.current.lock().unwrap() = Some(StreamHandle {
            request_id,
            task,
            partial,
            cancel_flag,
            in_flight,
            in_flight_count,
        });

        Ok(CommandOutcome::Started { request_id })
    }

    async fn cancel(&self, request_id: RequestId) -> CommandOutcome {
        if self
            .active
            .compare_exchange(request_id, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return CommandOutcome::Noop;
        }

        let handle = self.current.lock().unwrap().take();
        let (task, partial, cancel_flag, in_flight, in_flight_count) = match handle {
            Some(handle) if handle.request_id == request_id => (
                Some(handle.task),
                Some(handle.partial),
                Some(handle.cancel_flag),
                Some(handle.in_flight),
                Some(handle.in_flight_count),
            ),
            _ => (None, None, None, None, None),
        };

        if let Some(flag) = &cancel_flag {
            flag.store(true, Ordering::SeqCst);
        }

        // Espera a task parar de verdade: depois disso ela não escreve mais no
        // histórico, e um novo turno pode começar com o histórico consistente.
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }

        if let (Some(notify), Some(count)) = (in_flight, in_flight_count) {
            loop {
                let notified = notify.notified();
                if count.load(Ordering::SeqCst) == 0 {
                    break;
                }
                notified.await;
            }
        }

        let had_pending = !self.pending.lock().unwrap().is_empty();
        close_unanswered(&self.session, &self.pending, "cancelado pelo usuário");

        if !had_pending {
            let partial_text = partial
                .map(|partial| partial.lock().unwrap().clone())
                .unwrap_or_default();
            if !partial_text.is_empty() {
                let _ = self.session.record_assistant_once(&partial_text);
            }
        }

        self.events.publish(Event::StreamFinished {
            request_id,
            prompt_tokens: None,
            cached_tokens: None,
            completion_tokens: None,
        });
        CommandOutcome::Cancelled
    }

    pub fn load_antigravity_credentials(
        store: &Store,
    ) -> Option<tupi_providers::antigravity::AntigravityCredentials> {
        match store.provider_credentials("antigravity") {
            Ok(Some(raw)) => {
                if let Some(creds) =
                    tupi_providers::antigravity::AntigravityCredentials::from_json_str(&raw)
                {
                    return Some(creds);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "falha ao ler provedor Antigravity do redb");
            }
        }

        if let Ok(Some(raw)) = store.setting("antigravity_credentials")
            && let Some(creds) =
                tupi_providers::antigravity::AntigravityCredentials::from_json_str(&raw)
        {
            let _ = store.save_provider_credentials("antigravity", &raw);
            return Some(creds);
        }

        None
    }

    pub fn save_antigravity_credentials(
        store: &Store,
        creds: &tupi_providers::antigravity::AntigravityCredentials,
    ) -> Result<(), tupi_store::StoreError> {
        let json = serde_json::to_string(creds)
            .map_err(|error| tupi_store::StoreError::Corrupt(error.to_string()))?;
        store.save_provider_credentials("antigravity", &json)
    }

    /// Credenciais do `openai-plan` vivem em `provider_credentials("openai-plan")`.
    pub fn load_openai_plan_credentials(
        store: &Store,
    ) -> Option<tupi_providers::openai_plan::OpenAiPlanCredentials> {
        match store.provider_credentials(tupi_providers::openai_plan::PROVIDER_ID) {
            Ok(Some(raw)) => {
                if let Some(creds) =
                    tupi_providers::openai_plan::OpenAiPlanCredentials::from_json_str(&raw)
                {
                    return Some(creds);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "falha ao ler credenciais do openai-plan no redb");
            }
        }

        None
    }

    /// Grava a credencial inteira: login e refresh passam por aqui, então o
    /// token renovado substitui o vencido no mesmo registro.
    pub fn save_openai_plan_credentials(
        store: &Store,
        creds: &tupi_providers::openai_plan::OpenAiPlanCredentials,
    ) -> Result<(), tupi_store::StoreError> {
        let json = serde_json::to_string(creds)
            .map_err(|error| tupi_store::StoreError::Corrupt(error.to_string()))?;
        store.save_provider_credentials(tupi_providers::openai_plan::PROVIDER_ID, &json)
    }

    pub fn register_openai_plan_credentials(
        registry: &ProviderRegistry,
        creds: tupi_providers::openai_plan::OpenAiPlanCredentials,
        store: Option<Arc<Store>>,
    ) {
        let mut provider = tupi_providers::openai_plan::OpenAiPlanProvider::new(creds);
        if let Some(store) = store {
            let hook: tupi_providers::openai_plan::RefreshHook = Arc::new(move |updated| {
                if let Err(error) = Self::save_openai_plan_credentials(&store, updated) {
                    tracing::warn!(
                        %error,
                        "falha ao persistir credenciais renovadas do openai-plan no redb"
                    );
                }
            });
            provider = provider.with_on_refresh(hook);
        }
        registry.register(Arc::new(provider));
    }

    /// Credenciais do `openrouter` vivem em `provider_credentials("openrouter")`.
    pub fn load_openrouter_credentials(
        store: &Store,
    ) -> Option<tupi_providers::openrouter::OpenRouterCredentials> {
        match store.provider_credentials(tupi_providers::openrouter::PROVIDER_ID) {
            Ok(Some(raw)) => {
                if let Some(creds) =
                    tupi_providers::openrouter::OpenRouterCredentials::from_json_str(&raw)
                {
                    return Some(creds);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "falha ao ler credenciais do openrouter no redb");
            }
        }

        None
    }

    pub fn save_openrouter_credentials(
        store: &Store,
        creds: &tupi_providers::openrouter::OpenRouterCredentials,
    ) -> Result<(), tupi_store::StoreError> {
        let json = creds
            .to_json_string()
            .map_err(|error| tupi_store::StoreError::Corrupt(error.to_string()))?;
        store.save_provider_credentials(tupi_providers::openrouter::PROVIDER_ID, &json)
    }

    pub fn register_openrouter_credentials(
        registry: &ProviderRegistry,
        creds: tupi_providers::openrouter::OpenRouterCredentials,
    ) {
        registry.register(Arc::new(
            tupi_providers::openrouter::OpenRouterProvider::new(creds.api_key),
        ));
    }

    pub fn load_selected_model(store: &Store) -> Option<(String, String)> {
        let prov = match store.setting("selected_provider") {
            Ok(Some(value)) if !value.trim().is_empty() => value,
            _ => return None,
        };
        let model = match store.setting("selected_model") {
            Ok(Some(value)) if !value.trim().is_empty() => value,
            _ => return None,
        };
        Some((prov, model))
    }

    pub fn save_selected_model(
        store: &Store,
        provider: &str,
        model: &str,
    ) -> Result<(), tupi_store::StoreError> {
        store.save_setting("selected_provider", provider)?;
        store.save_setting("selected_model", model)
    }

    pub fn register_antigravity_credentials(
        registry: &ProviderRegistry,
        creds: tupi_providers::antigravity::AntigravityCredentials,
        store: Option<Arc<Store>>,
    ) {
        let mut provider = tupi_providers::antigravity::AntigravityProvider::new(creds);
        if let Some(store) = store {
            provider = provider.with_on_refresh(move |updated| {
                if let Err(error) = Self::save_antigravity_credentials(&store, updated) {
                    tracing::warn!(%error, "falha ao persistir token Antigravity atualizado no redb");
                }
            });
        }
        tupi_providers::antigravity::register_provider(registry, provider);
    }

    fn is_legacy_antigravity_cache(provider_id: &str, models: &[String]) -> bool {
        provider_id == "antigravity"
            && models
                .iter()
                .any(|model| model == "antigravity-gemini-3.8-flash")
    }

    /// Ids que o `/connect` sabe conectar sem credencial no redb. Ficam aqui,
    /// no app, e não na TUI: a lista de ids é contrato de quem tem ramo de login.
    pub const CONNECTABLE_PROVIDER_IDS: &[&str] = tupi_kernel::CONNECTABLE_PROVIDER_IDS;

    /// Provedores conhecidos para o autocomplete de `/connect `: os já
    /// registrados mais os conectoráveis ainda sem credencial. Sem essa união um
    /// provedor recém-adicionado só entraria na lista depois do primeiro login,
    /// deixando o id indescobrível — foi o que aconteceu com `openai-plan`.
    pub fn connectable_providers(registry: &ProviderRegistry) -> Vec<String> {
        let mut ids = registry.ids();
        for id in Self::CONNECTABLE_PROVIDER_IDS {
            let id = (*id).to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids.sort();
        ids
    }

    /// Resolve o alvo do `/connect` para um id conectorável. Id exato vence; na
    /// falta dele, prefixo único serve de atalho (`/connect openai` →
    /// `openai-plan`). Prefixo ambíguo ou desconhecido devolve `None`, para o
    /// comando falhar com a mensagem de sempre.
    pub fn resolve_connect_provider(requested: &str) -> Option<&'static str> {
        let want = requested.trim().to_ascii_lowercase();
        if want.is_empty() {
            return None;
        }
        if let Some(exact) = Self::CONNECTABLE_PROVIDER_IDS
            .iter()
            .find(|id| **id == want)
        {
            return Some(*exact);
        }
        let mut matches = Self::CONNECTABLE_PROVIDER_IDS
            .iter()
            .filter(|id| id.starts_with(&want));
        let first = *matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(first)
    }

    pub fn sync_connected_providers(registry: &ProviderRegistry, store: Option<&Arc<Store>>) {
        let Some(store) = store else { return };
        let Ok(connected) = store.connected_providers() else {
            return;
        };
        for id in connected {
            if id == "antigravity" && registry.get("antigravity").is_none() {
                if let Some(creds) = Self::load_antigravity_credentials(store) {
                    Self::register_antigravity_credentials(
                        registry,
                        creds,
                        Some(Arc::clone(store)),
                    );
                }
            }
            if id == tupi_providers::openai_plan::PROVIDER_ID
                && registry
                    .get(tupi_providers::openai_plan::PROVIDER_ID)
                    .is_none()
                && let Some(creds) = Self::load_openai_plan_credentials(store)
            {
                Self::register_openai_plan_credentials(registry, creds, Some(Arc::clone(store)));
            }
            if id == tupi_providers::openrouter::PROVIDER_ID
                && registry
                    .get(tupi_providers::openrouter::PROVIDER_ID)
                    .is_none()
                && let Some(creds) = Self::load_openrouter_credentials(store)
            {
                Self::register_openrouter_credentials(registry, creds);
            }
        }
    }
}

#[async_trait]
impl CommandHandler for App {
    async fn handle(&self, command: Command) -> Result<CommandOutcome, CommandError> {
        let info = self
            .telemetry
            .is_enabled()
            .then(|| crate::telemetry::CommandInfo::new(&command));
        if let Some(info) = &info {
            self.telemetry.record(info.started());
        }

        let started = std::time::Instant::now();
        let result = async {
            match &command {
                Command::ListSessions => return self.list_sessions_command(),
                Command::ResumeSession { id } => return self.resume_session_command(id),
                Command::DeleteSession { id } => return self.delete_session_command(id),
                _ => {}
            }
            match command {
                Command::ListSessions => Ok(CommandOutcome::Noop),
                Command::ResumeSession { .. } => Ok(CommandOutcome::Noop),
                Command::DeleteSession { .. } => Ok(CommandOutcome::Noop),
                Command::SendMessage { text } => self.send_message(text),
                Command::RunWorkflow { name, extra } => self.run_workflow(&name, &extra),
                Command::CancelStream { request_id } => Ok(self.cancel(request_id).await),
                Command::SetModel { model } => self.set_model(model),
                Command::Memory { action } => Ok(self.memory_command(action)),
                Command::ResumeSdd { slug } => self.resume_sdd(&slug),
                Command::ToggleMode => {
                    let next = match self.mode() {
                        tupi_kernel::AgentMode::Execution => tupi_kernel::AgentMode::Sdd,
                        tupi_kernel::AgentMode::Sdd => tupi_kernel::AgentMode::Docs,
                        tupi_kernel::AgentMode::Docs => tupi_kernel::AgentMode::Execution,
                    };
                    self.apply_mode(next)
                }
                Command::SetMode { mode } => self.apply_mode(mode),
                Command::SetThinking { mode } => self.set_thinking(mode),
                Command::CycleThinking => {
                    let ladders = tupi_domain::THINKING_MODES.len() as u8;
                    let next = (crate::thinking::code(self.thinking()) + 1) % ladders;
                    self.set_thinking(crate::thinking::from_code(next))
                }
                Command::NewSession => {
                    let request_id = self.active.swap(0, Ordering::SeqCst);
                    if request_id != 0 {
                        self.cancel(request_id).await;
                    }

                    close_unanswered(&self.session, &self.pending, "nova sessão iniciada");
                    self.session.finish_session(self.mode());
                    self.session.replace_messages(Vec::new());
                    self.memory.new_session();
                    self.sdd_flow_started.store(false, Ordering::SeqCst);

                    Ok(CommandOutcome::SessionReset)
                }
                Command::ToggleShowPrompts => {
                    let enabled = !self.show_prompts.load(Ordering::SeqCst);

                    if let Some(store) = self.store.as_ref()
                        && let Err(error) = store
                            .save_setting(crate::debug::SHOW_PROMPTS_KEY, crate::debug::value(enabled))
                    {
                        return Err(CommandError::Internal(format!(
                            "falha ao gravar configuração: {error}"
                        )));
                    }

                    self.show_prompts.store(enabled, Ordering::SeqCst);
                    Ok(CommandOutcome::ShowPrompts { enabled })
                }
                Command::RefreshModels => {
                    let registry = self.registry.clone();
                    let events = self.events.clone();
                    let store = self.store.clone();
                    let telemetry = self.telemetry.clone();

                    tokio::spawn(async move {
                        let started = std::time::Instant::now();
                        let now_unix = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_secs())
                            .unwrap_or(0);

                        Self::sync_connected_providers(&registry, store.as_ref());
                        let provider_ids = registry.ids();
                        let mut aggregated = Vec::new();
                        let mut last_error = None;

                        for id in &provider_ids {
                            if registry.catalog_disabled(id) {
                                continue;
                            }

                            // O catálogo local depende da memória livre agora.
                            let cached = match store
                                .as_ref()
                                .filter(|_| id != tupi_providers::local::PROVIDER_ID)
                            {
                                Some(store) => {
                                    let store = Arc::clone(store);
                                    let id_clone = id.clone();
                                    tokio::task::spawn_blocking(move || store.models(&id_clone))
                                        .await
                                        .ok()
                                        .and_then(Result::ok)
                                        .flatten()
                                }
                                None => None,
                            };

                            let mut models = if let Some(entry) = cached.as_ref()
                                && entry.is_fresh(now_unix, MODELS_TTL_SECS)
                                && !entry.models.is_empty()
                                && !Self::is_legacy_antigravity_cache(id, &entry.models)
                            {
                                entry.models.clone()
                            } else {
                                match registry.raw_model_catalog(id).await {
                                    Ok(models) => {
                                        if let Some(store) = store.as_ref() {
                                            let store = Arc::clone(store);
                                            let id_clone = id.clone();
                                            let to_save = models.clone();
                                            let _ = tokio::task::spawn_blocking(move || {
                                                store.save_models(&id_clone, &to_save, now_unix)
                                            })
                                            .await;
                                        }
                                        models
                                    }
                                    Err(e) => {
                                        last_error = Some(e.to_string());
                                        cached.map(|e| e.models).unwrap_or_default()
                                    }
                                }
                            };
                            registry.filter_models(id, &mut models);

                            // Sempre qualificado: ids do OpenRouter já contêm uma
                            // barra (`anthropic/...`, `openrouter/auto`) e o
                            // `set_model` divide no primeiro `/`.
                            for m in models {
                                aggregated.push(format!("{id}/{m}"));
                            }
                        }

                        telemetry.record(crate::telemetry::TelemetryEvent::ModelsRefreshed(
                            crate::telemetry::ModelsRefreshed {
                                source: "aggregated".to_string(),
                                count: aggregated.len(),
                                models: aggregated.clone(),
                                duration_us: crate::telemetry::micros(started.elapsed()),
                                ok: true,
                                error: None,
                                error_kind: None,
                                http_status: None,
                            },
                        ));

                        if aggregated.is_empty() && last_error.is_some() {
                            events.publish(Event::ModelsFailed {
                                message: last_error.unwrap(),
                            });
                        } else {
                            events.publish(Event::ModelsLoaded { models: aggregated });
                        }
                    });

                    Ok(CommandOutcome::Noop)
                }
                Command::Connect { provider, api_key } => {
                let Some(provider) = Self::resolve_connect_provider(&provider) else {
                    return Err(CommandError::Internal(
                        "provedor desconhecido; use /connect <provedor>".to_string(),
                    ));
                };

                if provider == tupi_providers::openrouter::PROVIDER_ID {
                    let Some(api_key) = api_key
                        .map(|key| key.trim().to_string())
                        .filter(|key| !key.is_empty())
                    else {
                        return Err(CommandError::Internal(
                            "use /connect openrouter <api-key>".to_string(),
                        ));
                    };
                    let Some(guard) = ConnectGuard::acquire(&self.connect_in_flight) else {
                        return Err(CommandError::Internal(
                            "conexão já em andamento".to_string(),
                        ));
                    };

                    let events = self.events.clone();
                    let registry = self.registry.clone();
                    let store = self.store.clone();
                    let initialize_config = self.openrouter_config_initializer.clone();

                    tokio::spawn(async move {
                        let _guard = guard;
                        let provider =
                            tupi_providers::openrouter::OpenRouterProvider::new(api_key.clone());

                        if let Err(error) = provider.validate_key().await {
                            events.publish(Event::Notice {
                                message: format!("Falha ao conectar OpenRouter: {error}"),
                            });
                            return;
                        }

                        let creds = tupi_providers::openrouter::OpenRouterCredentials { api_key };
                        let mut save_error = None;
                        if let Some(store_ref) = store.as_ref() {
                            let store_clone = Arc::clone(store_ref);
                            let creds_clone = creds.clone();
                            match tokio::task::spawn_blocking(move || {
                                Self::save_openrouter_credentials(&store_clone, &creds_clone)
                            })
                            .await
                            {
                                Ok(Ok(())) => {}
                                Ok(Err(error)) => {
                                    tracing::warn!(
                                        %error,
                                        "falha ao salvar credenciais do openrouter no redb"
                                    );
                                    save_error = Some(error.to_string());
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        "falha na tarefa de salvamento do openrouter"
                                    );
                                    save_error = Some(error.to_string());
                                }
                            }
                        } else {
                            save_error = Some("banco local redb indisponível".to_string());
                        }

                        Self::register_openrouter_credentials(&registry, creds);

                        if let Some(initialize) = initialize_config {
                            let result = tokio::task::spawn_blocking(move || initialize()).await;
                            let error = match result {
                                Ok(Ok(())) => None,
                                Ok(Err(error)) => Some(error),
                                Err(error) => Some(error.to_string()),
                            };
                            if let Some(error) = error {
                                events.publish(Event::Notice {
                                    message: format!(
                                        "Falha ao inicializar providers.openrouter.allowed_models: {error}"
                                    ),
                                });
                            }
                        }

                        let message = if let Some(err) = save_error {
                            format!("OpenRouter conectado, mas falhou ao salvar no redb: {err}")
                        } else if registry.catalog_disabled(tupi_providers::openrouter::PROVIDER_ID) {
                            "OpenRouter conectado e salvo! Configure providers.openrouter.allowed_models em ai.project.json e reinicie.".to_string()
                        } else {
                            "OpenRouter conectado e salvo! Digite /models para selecionar o modelo."
                                .to_string()
                        };
                        events.publish(Event::Notice { message });
                    });

                    return Ok(CommandOutcome::Started { request_id: 0 });
                }

                if api_key.is_some() {
                    return Err(CommandError::Internal(format!(
                        "provedor '{provider}' não aceita chave em /connect"
                    )));
                }

                    if provider == "antigravity" {
                        let events = self.events.clone();
                        let registry = self.registry.clone();
                        let store = self.store.clone();

                        tokio::spawn(async move {
                            events.publish(Event::Notice {
                                message: "Abrindo navegador para autenticação no Google...".to_string(),
                            });

                            let notify_events = events.clone();
                            let flow_res = tupi_providers::antigravity::run_login_flow(true, move |url| {
                                notify_events.publish(Event::Notice {
                                    message: format!("Acesse para login: {url}"),
                                });
                            })
                            .await;

                            match flow_res {
                                Ok(creds) => {
                                    let mut save_error: Option<String> = None;
                                    if let Some(store_ref) = store.as_ref() {
                                        let store_clone = Arc::clone(store_ref);
                                        let creds_clone = creds.clone();
                                        match tokio::task::spawn_blocking(move || {
                                            Self::save_antigravity_credentials(&store_clone, &creds_clone)?;
                                            if Self::load_selected_model(&store_clone).is_none() {
                                                Self::save_selected_model(
                                                    &store_clone,
                                                    "antigravity",
                                                    tupi_providers::antigravity::DEFAULT_MODEL,
                                                )?;
                                            }
                                            Ok::<(), tupi_store::StoreError>(())
                                        })
                                        .await
                                        {
                                            Ok(Ok(())) => {}
                                            Ok(Err(error)) => {
                                                tracing::warn!(%error, "falha ao salvar credenciais Antigravity no redb");
                                                save_error = Some(error.to_string());
                                            }
                                            Err(error) => {
                                                tracing::warn!(%error, "falha na tarefa de salvamento Antigravity");
                                                save_error = Some(error.to_string());
                                            }
                                        }
                                    } else {
                                        save_error = Some("banco local redb indisponível".to_string());
                                    }

                                    Self::register_antigravity_credentials(
                                        &registry,
                                        creds,
                                        store.clone(),
                                    );

                                    if let Some(store_ref) = store.as_ref()
                                        && !registry.catalog_disabled("antigravity")
                                        && let Ok(models) = registry.raw_model_catalog("antigravity").await
                                    {
                                        let now_unix = SystemTime::now()
                                            .duration_since(UNIX_EPOCH)
                                            .map(|elapsed| elapsed.as_secs())
                                            .unwrap_or(0);
                                        let store_clone = Arc::clone(store_ref);
                                        let _ = tokio::task::spawn_blocking(move || {
                                            store_clone.save_models("antigravity", &models, now_unix)
                                        })
                                        .await;
                                    }

                                    let message = if let Some(err) = save_error {
                                        format!("Antigravity conectado, mas falhou ao salvar no redb: {err}")
                                    } else {
                                        "Antigravity conectado e salvo! Digite /models para selecionar o modelo.".to_string()
                                    };

                                    events.publish(Event::Notice {
                                        message,
                                    });
                                }
                                Err(err) => {
                                    events.publish(Event::Notice {
                                        message: format!("Falha na autenticação Antigravity: {err}"),
                                    });
                                }
                            }
                        });

                        Ok(CommandOutcome::Started { request_id: 0 })
                    } else if provider == tupi_providers::openai_plan::PROVIDER_ID {
                        let events = self.events.clone();
                        let registry = self.registry.clone();
                        let store = self.store.clone();

                        tokio::spawn(async move {
                            events.publish(Event::Notice {
                                message: "Abrindo navegador para autenticação na conta ChatGPT..."
                                    .to_string(),
                            });

                            let notify_events = events.clone();
                            let flow_res =
                                tupi_providers::openai_plan::run_login_flow(true, move |url| {
                                    notify_events.publish(Event::Notice {
                                        message: format!("Acesse para login: {url}"),
                                    });
                                })
                                .await;

                            match flow_res {
                                Ok(creds) => {
                                    let mut save_error: Option<String> = None;
                                    if let Some(store_ref) = store.as_ref() {
                                        let store_clone = Arc::clone(store_ref);
                                        let creds_clone = creds.clone();
                                        match tokio::task::spawn_blocking(move || {
                                            Self::save_openai_plan_credentials(
                                                &store_clone,
                                                &creds_clone,
                                            )?;
                                            if Self::load_selected_model(&store_clone).is_none()
                                                && let Some(model) =
                                                    tupi_providers::openai_plan::models()
                                                        .into_iter()
                                                        .next()
                                            {
                                                Self::save_selected_model(
                                                    &store_clone,
                                                    tupi_providers::openai_plan::PROVIDER_ID,
                                                    &model,
                                                )?;
                                            }
                                            Ok::<(), tupi_store::StoreError>(())
                                        })
                                        .await
                                        {
                                            Ok(Ok(())) => {}
                                            Ok(Err(error)) => {
                                                tracing::warn!(%error, "falha ao salvar credenciais do openai-plan no redb");
                                                save_error = Some(error.to_string());
                                            }
                                            Err(error) => {
                                                tracing::warn!(%error, "falha na tarefa de salvamento do openai-plan");
                                                save_error = Some(error.to_string());
                                            }
                                        }
                                    } else {
                                        save_error =
                                            Some("banco local redb indisponível".to_string());
                                    }

                                    Self::register_openai_plan_credentials(
                                        &registry,
                                        creds,
                                        store.clone(),
                                    );

                                    if let Some(store_ref) = store.as_ref()
                                        && !registry.catalog_disabled(tupi_providers::openai_plan::PROVIDER_ID)
                                        && let Ok(models) = registry.raw_model_catalog(tupi_providers::openai_plan::PROVIDER_ID).await
                                    {
                                        let now_unix = SystemTime::now()
                                            .duration_since(UNIX_EPOCH)
                                            .map(|elapsed| elapsed.as_secs())
                                            .unwrap_or(0);
                                        let store_clone = Arc::clone(store_ref);
                                        let _ = tokio::task::spawn_blocking(move || {
                                            store_clone.save_models(
                                                tupi_providers::openai_plan::PROVIDER_ID,
                                                &models,
                                                now_unix,
                                            )
                                        })
                                        .await;
                                    }

                                    let message = if let Some(err) = save_error {
                                        format!(
                                            "OpenAI (plano ChatGPT) conectado, mas falhou ao salvar no redb: {err}"
                                        )
                                    } else {
                                        "OpenAI (plano ChatGPT) conectado e salvo! Digite /models para selecionar o modelo.".to_string()
                                    };

                                    events.publish(Event::Notice { message });
                                }
                                Err(err) => {
                                    events.publish(Event::Notice {
                                        message: format!(
                                            "Falha na autenticação OpenAI (plano ChatGPT): {err}"
                                        ),
                                    });
                                }
                            }
                        });

                        Ok(CommandOutcome::Started { request_id: 0 })
                    } else {
                        Err(CommandError::Internal(
                            "provedor desconhecido; use /connect <provedor>".to_string(),
                        ))
                    }
                }
            }
        }
        .await;

        if let Some(info) = &info {
            self.telemetry
                .record(info.finished(started.elapsed(), &result));
        }

        result
    }
}

#[async_trait]
impl QueryHandler for App {
    async fn query(&self, query: Query) -> Result<QueryResult, QueryError> {
        let info = self
            .telemetry
            .is_enabled()
            .then(|| crate::telemetry::QueryInfo::new(&query));
        if let Some(info) = &info {
            self.telemetry.record(info.started());
        }

        let started = std::time::Instant::now();
        let result = async {
            match query {
                Query::History => Ok(QueryResult::History(self.session.messages())),
                Query::ListProviders => Ok(QueryResult::Providers(Self::connectable_providers(
                    &self.registry,
                ))),
                Query::ListModels => {
                    let id = self.provider_id.lock().unwrap().clone();
                    let provider = self.registry.get(&id).ok_or_else(|| {
                        QueryError::Internal(format!("provedor '{}' não registrado", id))
                    })?;
                    Ok(QueryResult::Models(provider.list_models().await?))
                }
                Query::ListWorkflows => Ok(QueryResult::Workflows(self.workflows.list())),
                // O kernel só fixa o contrato: resumir os planos (e filtrar por
                // status) é responsabilidade da camada app.
                Query::ListSddSpecs => {
                    use tupi_domain::sdd::{SddSpecStatus, SddSpecSummary};
                    use tupi_tools::sdd::{SddPlanStatus, SddTaskStatus};

                    let store = self.sdd_store.as_ref().ok_or_else(|| {
                        QueryError::Internal(
                            "listagem de planos SDD indisponível: app sem SddStore".to_string(),
                        )
                    })?;
                    // `FsSddStore` ignora o repo_key hoje, então a ausência dele
                    // não impede a listagem.
                    let repo_key = self.repo_key.clone().unwrap_or_default();
                    let plans = store.list(&repo_key).map_err(QueryError::Internal)?;
                    let specs = plans
                        .into_iter()
                        .filter_map(|plan| {
                            // `Closed` é plano fechado para execução e
                            // `Failed` é execução que pode ser retomada: ambos
                            // continuam na lista. Só `Completed` sai.
                            let status = match plan.status {
                                SddPlanStatus::Draft | SddPlanStatus::Closed => {
                                    SddSpecStatus::Draft
                                }
                                SddPlanStatus::Completed => SddSpecStatus::Completed,
                                SddPlanStatus::Failed => SddSpecStatus::Failed,
                            };
                            let summary = SddSpecSummary::new(
                                plan.slug,
                                plan.title,
                                status,
                                plan.tasks
                                    .iter()
                                    .filter(|task| task.status != SddTaskStatus::Done)
                                    .count(),
                                plan.tasks.len(),
                            );
                            summary.is_resumable().then_some(summary)
                        })
                        .collect();
                    Ok(QueryResult::SddSpecs(specs))
                }
            }
        }
        .await;

        if let Some(info) = &info {
            self.telemetry
                .record(info.finished(started.elapsed(), &result));
        }

        result
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    use async_trait::async_trait;
    use tupi_kernel::{ChatRequest, Provider, ProviderError, ProviderEvent, ProviderStream};

    struct Scripted {
        scripts: Mutex<Vec<Vec<Result<ProviderEvent, ProviderError>>>>,
        requests: Mutex<Vec<ChatRequest>>,
    }

    #[async_trait]
    impl Provider for Scripted {
        fn id(&self) -> &str {
            "scripted"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
            self.requests.lock().unwrap().push(request);
            let next = self.scripts.lock().unwrap().remove(0);
            Ok(Box::pin(futures_util::stream::iter(next)))
        }
    }

    fn registry(provider: Arc<dyn Provider>) -> ProviderRegistry {
        let registry = ProviderRegistry::new();
        registry.register(provider);
        registry
    }

    fn text(text: &str) -> Vec<Result<ProviderEvent, ProviderError>> {
        vec![Ok(ProviderEvent::Text(text.to_string()))]
    }

    fn app_with_prefix(provider: Arc<dyn Provider>, bus: EventBus, prefix: &str) -> Arc<App> {
        App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            ToolRegistry::new(),
            prefix.to_string(),
        )
    }

    async fn wait_for_finished(rx: &mut tokio::sync::broadcast::Receiver<Event>) {
        while let Ok(event) = rx.recv().await {
            if matches!(event, Event::StreamFinished { .. }) {
                return;
            }
        }
    }

    #[tokio::test]
    async fn system_prefix_is_the_first_message_of_every_request() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(Scripted {
            scripts: Mutex::new(vec![text("um"), text("dois")]),
            requests: Mutex::new(Vec::new()),
        });
        let app = app_with_prefix(provider.clone(), bus, "PREFIXO");

        app.handle(Command::SendMessage { text: "a".into() })
            .await
            .unwrap();
        wait_for_finished(&mut rx).await;
        app.handle(Command::SendMessage { text: "b".into() })
            .await
            .unwrap();
        wait_for_finished(&mut rx).await;

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests[0].messages[0].role, Role::System);
        assert_eq!(requests[0].messages[0].content, "PREFIXO");
        assert_eq!(requests[1].messages[0], requests[0].messages[0]);
    }

    #[tokio::test]
    async fn reasoning_content_is_replayed_in_the_next_request() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(Scripted {
            scripts: Mutex::new(vec![
                vec![
                    Ok(ProviderEvent::Reasoning("penso no passo".to_string())),
                    Ok(ProviderEvent::ToolCalls(vec![ToolCall {
                        id: "c1".to_string(),
                        name: "inexistente".to_string(),
                        arguments: "{}".to_string(),
                    }])),
                ],
                text("feito"),
            ]),
            requests: Mutex::new(Vec::new()),
        });
        let app = app_with_prefix(provider.clone(), bus, "PREFIXO");

        app.handle(Command::SendMessage { text: "a".into() })
            .await
            .unwrap();
        wait_for_finished(&mut rx).await;

        let requests = provider.requests.lock().unwrap();
        assert!(requests.len() >= 2, "esperava um segundo passo");
        let assistant = requests[1]
            .messages
            .iter()
            .find(|message| message.role == Role::Assistant)
            .expect("mensagem do assistente no segundo passo");
        assert_eq!(
            assistant.reasoning_content.as_deref(),
            Some("penso no passo"),
            "o thinking mode exige o reasoning_content de volta quando há tools"
        );
    }

    #[tokio::test]
    async fn empty_prefix_sends_no_system_message() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(Scripted {
            scripts: Mutex::new(vec![text("ok")]),
            requests: Mutex::new(Vec::new()),
        });
        let app = app_with_prefix(provider.clone(), bus, "");

        app.handle(Command::SendMessage { text: "a".into() })
            .await
            .unwrap();
        wait_for_finished(&mut rx).await;

        let requests = provider.requests.lock().unwrap();
        assert!(
            requests[0]
                .messages
                .iter()
                .all(|message| message.role != Role::System)
        );
    }

    #[tokio::test]
    async fn a_provider_that_charges_more_shrinks_the_next_budget() {
        use tupi_kernel::{Tool, ToolError, ToolSpec};

        struct BigEcho;

        impl Tool for BigEcho {
            fn effect(&self, _: &serde_json::Value) -> tupi_kernel::Effect {
                tupi_kernel::Effect::ReadOnly
            }

            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "big".to_string(),
                    description: "devolve muito texto".to_string(),
                    schema: serde_json::json!({"type": "object"}),
                }
            }

            fn call(&self, _arguments: serde_json::Value) -> Result<String, ToolError> {
                Ok("x".repeat(20_000))
            }
        }

        fn charged(tokens: u64) -> Vec<Result<ProviderEvent, ProviderError>> {
            vec![Ok(ProviderEvent::Usage {
                prompt_tokens: Some(tokens),
                cached_tokens: None,
                completion_tokens: None,
            })]
        }

        let bus = EventBus::new(128);
        let mut rx = bus.subscribe();
        let provider = Arc::new(Scripted {
            scripts: Mutex::new(vec![
                vec![
                    Ok(ProviderEvent::ToolCalls(vec![ToolCall {
                        id: "c1".to_string(),
                        name: "big".to_string(),
                        arguments: "{}".to_string(),
                    }])),
                    Ok(ProviderEvent::Usage {
                        prompt_tokens: Some(400_000),
                        cached_tokens: None,
                        completion_tokens: None,
                    }),
                ],
                {
                    let mut step = text("ok");
                    step.extend(charged(400_000));
                    step
                },
            ]),
            requests: Mutex::new(Vec::new()),
        });

        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(BigEcho));
        let app = App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        )
        .with_context_budget(10_000)
        .with_context_target(0)
        .with_context_recent_results(0);

        app.handle(Command::SendMessage { text: "a".into() })
            .await
            .unwrap();

        let mut trimmed = false;
        while let Ok(event) = rx.recv().await {
            if matches!(event, Event::ContextTrimmed { .. }) {
                trimmed = true;
            }
            if matches!(event, Event::StreamFinished { .. }) {
                break;
            }
        }

        assert!(
            trimmed,
            "o provider cobrou 400k e o orçamento do passo seguinte não encolheu"
        );
    }

    #[tokio::test]
    async fn the_prompt_estimate_counts_the_system_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("telemetry.jsonl");
        let telemetry = crate::telemetry::Telemetry::open(&path);
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let prefix = "PALAVRA ".repeat(200);
        let expected = tupi_domain::tokens::estimate_tokens(&prefix);
        let provider = Arc::new(Scripted {
            scripts: Mutex::new(vec![text("ok")]),
            requests: Mutex::new(Vec::new()),
        });
        let app = app_with_prefix(provider, bus, &prefix).with_telemetry(telemetry);

        app.handle(Command::SendMessage { text: "a".into() })
            .await
            .unwrap();
        wait_for_finished(&mut rx).await;

        let mut body = String::new();
        for _ in 0..200 {
            body = std::fs::read_to_string(&path).unwrap_or_default();
            if body.contains("\"prompt_sent\"") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let estimate = body
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value["event"] == "prompt_sent")
            .and_then(|value| value["estimate_tokens"].as_u64())
            .expect("prompt_sent");

        assert!(
            estimate >= expected as u64,
            "estimate {estimate} não contou o prefixo ({expected})"
        );
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn the_observed_scale_halves_when_the_provider_charges_double() {
        assert_eq!(observed_scale(1_000, 2_000), Some(SCALE_ONE / 2));
    }

    #[test]
    fn the_observed_scale_is_ignored_without_numbers() {
        assert_eq!(observed_scale(0, 100), None);
        assert_eq!(observed_scale(100, 0), None);
    }

    #[test]
    fn the_observed_scale_is_bounded() {
        assert_eq!(observed_scale(1_000, 100_000), Some(SCALE_MIN));
        assert_eq!(observed_scale(1_000, 1), Some(SCALE_MAX));
    }

    #[test]
    fn a_scaled_budget_shrinks_when_the_app_underestimates() {
        assert_eq!(scaled_budget(32_000, SCALE_ONE / 2), 16_000);
        assert_eq!(scaled_budget(32_000, SCALE_ONE), 32_000);
    }

    #[test]
    fn a_scaled_estimate_multiplies_when_the_provider_charges_more() {
        assert_eq!(scaled_estimate(16_000, SCALE_ONE / 2), 32_000);
        assert_eq!(scaled_estimate(16_000, SCALE_ONE), 16_000);
    }

    #[test]
    fn the_scale_never_rises_inside_the_turn() {
        // Provider cobrando cada vez mais: nada disso pode inflar a escala no
        // meio do turno, senão a poda reabre e o prefixo cacheado morre.
        let mut scale = SCALE_ONE / 2 * 3;
        for observed in [SCALE_ONE * 2, SCALE_ONE * 3, SCALE_MAX] {
            let next = next_scale_in_turn(scale, Some(observed));
            assert_eq!(next, scale, "subiu no meio do turno: {scale} -> {next}");
            scale = next;
        }
        // Subestimativa cai no mesmo passo, sem média.
        assert_eq!(next_scale_in_turn(scale, Some(SCALE_ONE)), SCALE_ONE);
        assert_eq!(next_scale_in_turn(SCALE_ONE, Some(SCALE_MIN)), SCALE_MIN);
        assert_eq!(next_scale_in_turn(SCALE_ONE, None), SCALE_ONE);
    }

    #[test]
    fn the_scale_can_fall_on_every_step_of_the_turn() {
        let start = next_scale_at_turn_boundary(SCALE_MAX);
        let mut scale = start;
        for observed in [
            SCALE_MAX,
            SCALE_ONE * 3,
            SCALE_ONE * 2,
            SCALE_ONE,
            SCALE_MIN,
        ] {
            let next = next_scale_in_turn(scale, Some(observed));
            assert!(next <= scale, "passo subiu: {scale} -> {next}");
            scale = next;
        }
        assert_eq!(scale, SCALE_MIN);
        assert!(scale < start, "o turno não encolheu o orçamento");
    }

    #[test]
    fn the_scale_rises_only_at_the_turn_boundary() {
        let mut scale = SCALE_MIN;
        // Observações altas dentro do turno não sobem nada...
        for observed in [SCALE_MAX, SCALE_ONE * 2] {
            scale = next_scale_in_turn(scale, Some(observed));
            assert_eq!(scale, SCALE_MIN);
        }
        // ...e a virada é a única janela que sobe, meio caminho por turno.
        for _ in 0..4 {
            let next = next_scale_at_turn_boundary(scale);
            assert!(next > scale, "virada não subiu: {scale} -> {next}");
            assert!(next <= SCALE_ONE, "subiu além do neutro: {next}");
            scale = next;
        }
    }

    #[test]
    fn the_scale_stays_within_bounds_on_both_paths() {
        let currents = [0, 1, SCALE_MIN, SCALE_ONE, SCALE_MAX, u64::MAX];
        let observations = [
            None,
            Some(0),
            Some(1),
            Some(SCALE_MIN),
            Some(SCALE_ONE),
            Some(SCALE_MAX),
            Some(u64::MAX),
        ];
        for current in currents {
            for observed in observations {
                let next = next_scale_in_turn(current, observed);
                assert!(
                    (SCALE_MIN..=SCALE_MAX).contains(&next),
                    "no turno: {current} {observed:?} -> {next}"
                );
            }
            let boundary = next_scale_at_turn_boundary(current);
            assert!(
                (SCALE_MIN..=SCALE_MAX).contains(&boundary),
                "virada: {current} -> {boundary}"
            );
        }
    }

    #[test]
    fn tool_tokens_measure_the_json_the_provider_sends() {
        let specs = vec![tupi_kernel::ToolSpec {
            name: "read".into(),
            description: "lê um arquivo".into(),
            schema: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }];
        let json = serde_json::to_string(&tupi_kernel::tools_payload(&specs)).unwrap();

        assert_eq!(
            tool_spec_tokens(&specs),
            tupi_domain::tokens::estimate_tokens(&json)
        );
    }

    #[test]
    fn plan_context_scales_target_with_message_budget_when_fixed_tokens_are_large() {
        let mut messages = Vec::new();
        for index in 0..16 {
            messages.push(Message::user(format!(
                "turno {index}: {}",
                "palavra ".repeat(400)
            )));
            messages.push(Message::assistant(format!(
                "resposta {index}: {}",
                "palavra ".repeat(400)
            )));
        }

        // budget=20_000, target=10_000, fixed_tokens=10_000 -> message_budget=10_000.
        // Without scaling target proportionally to message_budget, message_target=10_000 == message_budget,
        // which disables amortized pruning and leaves estimate right near 10_000 instead of cutting to ~5_000.
        let planned = plan_context(&messages, 20_000, 10_000, 3, 10_000);

        assert!(planned.trimmed());
        assert!(
            planned.estimate <= 5_500,
            "expected amortized cut to <= 5_500 message tokens, got {}",
            planned.estimate
        );
    }

    #[test]
    fn plan_context_scales_target_smoothly_when_message_budget_is_just_above_target() {
        let mut messages = Vec::new();
        for index in 0..16 {
            messages.push(Message::user(format!(
                "turno {index}: {}",
                "palavra ".repeat(400)
            )));
            messages.push(Message::assistant(format!(
                "resposta {index}: {}",
                "palavra ".repeat(400)
            )));
        }

        // budget=32_000, target=16_000, fixed_tokens=15_500 -> message_budget=16_500.
        // Proportional target is 16_500 * 16_000 / 32_000 = 8_250 (leaving an 8_250-token amortization window),
        // NOT 16_000 (which would leave only a 500-token window before thrashing again).
        let planned = plan_context(&messages, 32_000, 16_000, 3, 15_500);

        assert!(planned.trimmed());
        assert_eq!(planned.budget, 8_250);
        assert!(
            planned.estimate <= 8_250,
            "expected amortized cut to <= 8_250 message tokens, got {}",
            planned.estimate
        );
    }
}
impl App {
    pub fn with_memory(self: Arc<Self>, root: std::path::PathBuf) -> Arc<Self> {
        self.memory.attach(root, None);
        self
    }

    /// Gancho que completa o `ai.project.json` com a janela do modelo em uso.
    ///
    /// Sem gancho (construtores de teste) nada toca em disco, e o erro de
    /// escrita fica dentro do closure: a troca de modelo nunca falha por I/O.
    pub fn with_model_recorder(
        mut self: Arc<Self>,
        recorder: Arc<dyn Fn(&str, &str) + Send + Sync>,
    ) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("App recém-criado")
            .model_recorder = Some(recorder);
        self
    }

    fn memory_command(&self, action: tupi_kernel::MemoryAction) -> tupi_kernel::CommandOutcome {
        match action {
            tupi_kernel::MemoryAction::List => {
                let (items, ids) = self.memory.list();
                tupi_kernel::CommandOutcome::Memory {
                    title: format!(
                        " memória · {} fato(s) · {} pendência(s) ",
                        items.len(),
                        self.memory.pending_count()
                    ),
                    items,
                    ids,
                }
            }
            tupi_kernel::MemoryAction::Search(query) => {
                let (items, ids) = self.memory.search(&query);
                tupi_kernel::CommandOutcome::Memory {
                    title: format!(" memória · busca · {} resultado(s) ", items.len()),
                    items,
                    ids,
                }
            }
            tupi_kernel::MemoryAction::Pending => tupi_kernel::CommandOutcome::Memory {
                title: " pendências ".to_string(),
                items: self.memory.pending_lines(),
                ids: Vec::new(),
            },
            tupi_kernel::MemoryAction::Forget(id) => {
                let found = self.memory.forget(&id);
                tupi_kernel::CommandOutcome::MemoryForgotten { id, found }
            }
            tupi_kernel::MemoryAction::Off => {
                self.memory.set_enabled(false);
                tupi_kernel::CommandOutcome::MemoryToggled { enabled: false }
            }
            tupi_kernel::MemoryAction::On => {
                self.memory.set_enabled(true);
                tupi_kernel::CommandOutcome::MemoryToggled { enabled: true }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use futures_util::StreamExt;
    use tupi_domain::{Event, Role, ToolCall};
    use tupi_kernel::{
        ChatRequest, Command, CommandError, CommandHandler, CommandOutcome, EventBus, Provider,
        ProviderError, ProviderEvent, ProviderRegistry, ProviderStream, Query, QueryHandler,
        QueryResult, Tool, ToolError, ToolRegistry, ToolSpec,
    };

    struct FakeProvider {
        tokens: Vec<&'static str>,
    }

    #[async_trait]
    impl Provider for FakeProvider {
        fn id(&self) -> &str {
            "fake"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            let items: Vec<Result<ProviderEvent, ProviderError>> = self
                .tokens
                .iter()
                .map(|token| Ok(ProviderEvent::Text((*token).to_string())))
                .collect();
            Ok(Box::pin(futures_util::stream::iter(items)))
        }
    }

    struct HangingProvider;

    #[async_trait]
    impl Provider for HangingProvider {
        fn id(&self) -> &str {
            "hanging"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            let first = futures_util::stream::iter(vec![Ok(ProviderEvent::Text("a".to_string()))]);
            Ok(Box::pin(first.chain(futures_util::stream::pending::<
                Result<ProviderEvent, ProviderError>,
            >())))
        }
    }

    struct FailingProvider;

    #[async_trait]
    impl Provider for FailingProvider {
        fn id(&self) -> &str {
            "failing"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            let items = vec![
                Ok(ProviderEvent::Text("a".to_string())),
                Err(ProviderError::Network("caiu".to_string())),
            ];
            Ok(Box::pin(futures_util::stream::iter(items)))
        }
    }

    struct ModelProvider;

    #[async_trait]
    impl Provider for ModelProvider {
        fn id(&self) -> &str {
            "models"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(vec![
                "deepseek-flash".to_string(),
                "deepseek-v4-pro".to_string(),
            ])
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            Ok(Box::pin(futures_util::stream::empty::<
                Result<ProviderEvent, ProviderError>,
            >()))
        }
    }

    fn registry(provider: Arc<dyn Provider>) -> ProviderRegistry {
        let registry = ProviderRegistry::new();
        registry.register(provider);
        registry
    }

    #[tokio::test]
    async fn list_models_query_returns_provider_models() {
        let app = App::new(
            registry(Arc::new(ModelProvider)),
            "models",
            "modelo".into(),
            EventBus::new(4),
        );

        let QueryResult::Models(models) = app.query(Query::ListModels).await.unwrap() else {
            panic!("esperava Models");
        };

        assert_eq!(
            models,
            vec!["deepseek-flash".to_string(), "deepseek-v4-pro".to_string()]
        );
    }

    /// Catálogo fixo de workflows para os testes de `/workflows/<nome>`.
    fn workflow_with_agent(name: &str, agent: &str) -> tupi_domain::Workflow {
        tupi_domain::Workflow {
            name: name.to_string(),
            description: String::new(),
            agent: Some(agent.to_string()),
            source: tupi_domain::WorkflowSource::LocalTupi,
            path: None,
            body: "# x\n".into(),
            shadowed: Vec::new(),
        }
    }

    #[tokio::test]
    async fn run_workflow_applies_the_declared_agent_mode() {
        let app = App::with_tools(
            registry(Arc::new(FakeProvider { tokens: vec!["ok"] })),
            "fake",
            "m".into(),
            EventBus::new(16),
            None,
            ToolRegistry::new(),
            "BASE".into(),
        )
        .with_workflows(Arc::new(crate::workflow::FixedIndex {
            workflows: vec![workflow_with_agent("plan", "sdd")],
        }));
        let outcome = app
            .handle(Command::RunWorkflow {
                name: "plan".into(),
                extra: String::new(),
            })
            .await
            .unwrap();
        assert!(matches!(outcome, CommandOutcome::Started { .. }));
        assert_eq!(app.mode(), tupi_kernel::AgentMode::Sdd);
    }

    #[tokio::test]
    async fn unknown_workflow_agent_keeps_the_mode() {
        let app = App::with_tools(
            registry(Arc::new(FakeProvider { tokens: vec!["ok"] })),
            "fake",
            "m".into(),
            EventBus::new(16),
            None,
            ToolRegistry::new(),
            "BASE".into(),
        )
        .with_workflows(Arc::new(crate::workflow::FixedIndex {
            workflows: vec![workflow_with_agent("x", "reviewer")],
        }));
        let outcome = app
            .handle(Command::RunWorkflow {
                name: "x".into(),
                extra: String::new(),
            })
            .await
            .unwrap();
        assert!(matches!(outcome, CommandOutcome::Started { .. }));
        assert_eq!(app.mode(), tupi_kernel::AgentMode::Execution);
    }

    #[test]
    fn sdd_lock_blocks_leaving_the_mode() {
        let app = App::new(
            registry(Arc::new(FakeProvider { tokens: vec![] })),
            "fake",
            "m".into(),
            EventBus::new(4),
        );
        app.mode
            .store(tupi_kernel::AgentMode::Sdd.as_u8(), Ordering::SeqCst);
        app.sdd_flow_started.store(true, Ordering::SeqCst);
        let outcome = app.apply_mode(tupi_kernel::AgentMode::Execution).unwrap();
        assert!(matches!(outcome, CommandOutcome::Noop));
        assert_eq!(app.mode(), tupi_kernel::AgentMode::Sdd);
    }

    fn fixed_workflows(names: &[&str]) -> Arc<crate::workflow::FixedIndex> {
        Arc::new(crate::workflow::FixedIndex {
            workflows: names
                .iter()
                .map(|name| tupi_domain::Workflow {
                    name: (*name).to_string(),
                    description: String::new(),
                    agent: None,
                    source: tupi_domain::WorkflowSource::LocalTupi,
                    path: None,
                    body: format!("# {name}\n\n1. enquadre\n"),
                    shadowed: Vec::new(),
                })
                .collect(),
        })
    }

    #[tokio::test]
    async fn a_workflow_turn_sends_the_steps_to_the_model() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let provider = Arc::new(FakeProvider { tokens: vec!["ok"] });
        let app = App::new(registry(provider), "fake", "modelo".into(), bus)
            .with_workflows(fixed_workflows(&["feature"]));

        let outcome = app
            .handle(Command::RunWorkflow {
                name: "feature".into(),
                extra: "no parser".into(),
            })
            .await
            .unwrap();
        assert!(matches!(outcome, CommandOutcome::Started { .. }));
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history[0].role, Role::User);
        assert!(history[0].content.contains("Siga o workflow `feature`"));
        assert!(history[0].content.contains("1. enquadre"));
        assert!(history[0].content.contains("Pedido do usuário: no parser"));
        assert_eq!(history[1].content, "ok");
    }

    #[tokio::test]
    async fn an_unknown_workflow_never_reaches_the_model() {
        let bus = EventBus::new(16);
        let provider = Arc::new(FakeProvider { tokens: vec!["ok"] });
        let app = App::new(registry(provider), "fake", "modelo".into(), bus)
            .with_workflows(fixed_workflows(&["feature"]));

        let error = app
            .handle(Command::RunWorkflow {
                name: "deploy".into(),
                extra: String::new(),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("deploy"));
        assert!(error.to_string().contains("feature"));

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert!(history.is_empty());
    }

    #[tokio::test]
    async fn a_workflow_without_a_name_explains_the_usage() {
        let bus = EventBus::new(8);
        let app = App::new(
            registry(Arc::new(FakeProvider { tokens: vec!["ok"] })),
            "fake",
            "modelo".into(),
            bus,
        );

        let error = app
            .handle(Command::RunWorkflow {
                name: "  ".into(),
                extra: String::new(),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("/workflows/"));
    }

    #[tokio::test]
    async fn send_message_publishes_tokens_and_appends_history() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let app = App::new(
            registry(Arc::new(FakeProvider {
                tokens: vec!["a", "b"],
            })),
            "fake",
            "modelo".into(),
            bus,
        );

        let outcome = app
            .handle(Command::SendMessage { text: "oi".into() })
            .await
            .unwrap();
        let CommandOutcome::Started { request_id } = outcome else {
            panic!("esperava Started");
        };

        assert_eq!(
            rx.recv().await.unwrap(),
            Event::Token {
                request_id,
                text: "a".into()
            }
        );
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::Token {
                request_id,
                text: "b".into()
            }
        );
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::StreamFinished {
                request_id,
                prompt_tokens: None,
                cached_tokens: None,
                completion_tokens: None,
            }
        );

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, "oi");
        assert_eq!(history[1].role, Role::Assistant);
        assert_eq!(history[1].content, "ab");
    }

    #[tokio::test]
    async fn second_send_while_streaming_is_busy() {
        let app = App::new(
            registry(Arc::new(HangingProvider)),
            "hanging",
            "modelo".into(),
            EventBus::new(16),
        );

        let first = app
            .handle(Command::SendMessage { text: "1".into() })
            .await
            .unwrap();
        assert!(matches!(first, CommandOutcome::Started { .. }));

        let second = app.handle(Command::SendMessage { text: "2".into() }).await;
        assert!(matches!(second, Err(CommandError::Busy)));
    }

    #[tokio::test]
    async fn cancel_appends_partial_and_finishes() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let app = App::new(
            registry(Arc::new(HangingProvider)),
            "hanging",
            "modelo".into(),
            bus,
        );

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage { text: "oi".into() })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        assert_eq!(
            rx.recv().await.unwrap(),
            Event::Token {
                request_id,
                text: "a".into()
            }
        );

        let outcome = app
            .handle(Command::CancelStream { request_id })
            .await
            .unwrap();
        assert_eq!(outcome, CommandOutcome::Cancelled);
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::StreamFinished {
                request_id,
                prompt_tokens: None,
                cached_tokens: None,
                completion_tokens: None,
            }
        );

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].role, Role::Assistant);
        assert_eq!(history[1].content, "a");
    }

    #[tokio::test]
    async fn failure_appends_partial_and_reports_error() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let app = App::new(
            registry(Arc::new(FailingProvider)),
            "failing",
            "modelo".into(),
            bus,
        );

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage { text: "oi".into() })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        assert_eq!(
            rx.recv().await.unwrap(),
            Event::Token {
                request_id,
                text: "a".into()
            }
        );
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::StreamFailed {
                request_id,
                message: "falha de rede: caiu".into()
            }
        );

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].role, Role::Assistant);
        assert_eq!(history[1].content, "a");
    }

    fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    struct ScriptedProvider {
        scripts: Mutex<VecDeque<Vec<Result<ProviderEvent, ProviderError>>>>,
        requests: Mutex<Vec<ChatRequest>>,
    }

    impl ScriptedProvider {
        fn new(scripts: Vec<Vec<Result<ProviderEvent, ProviderError>>>) -> Self {
            Self {
                scripts: Mutex::new(scripts.into()),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl Provider for ScriptedProvider {
        fn id(&self) -> &str {
            "scripted"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
            self.requests.lock().unwrap().push(request);
            let items = self.scripts.lock().unwrap().pop_front().expect("script");
            Ok(Box::pin(futures_util::stream::iter(items)))
        }
    }

    struct EchoTool {
        calls: AtomicUsize,
    }

    impl EchoTool {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl Tool for EchoTool {
        fn effect(&self, _: &serde_json::Value) -> tupi_kernel::Effect {
            tupi_kernel::Effect::ReadOnly
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo".into(),
                description: "ecoa os argumentos".into(),
                schema: serde_json::json!({"type": "object"}),
            }
        }

        fn call(&self, arguments: serde_json::Value) -> Result<String, ToolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(format!("eco: {arguments}"))
        }
    }

    fn app_with_tools(provider: Arc<dyn Provider>, bus: EventBus, tool: Arc<dyn Tool>) -> Arc<App> {
        let mut tools = ToolRegistry::new();
        tools.register(tool);
        App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        )
    }

    fn text_event(text: &str) -> Result<ProviderEvent, ProviderError> {
        Ok(ProviderEvent::Text(text.to_string()))
    }

    fn calls_event(calls: Vec<ToolCall>) -> Result<ProviderEvent, ProviderError> {
        Ok(ProviderEvent::ToolCalls(calls))
    }

    async fn wait_for_end(rx: &mut tokio::sync::broadcast::Receiver<Event>) {
        loop {
            match rx.recv().await.unwrap() {
                Event::StreamFinished { .. } | Event::StreamFailed { .. } => return,
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn tool_call_is_executed_and_the_model_is_called_again() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call("c1", "echo", "{\"n\":1}")])],
            vec![text_event("fim")],
        ]));
        let app = app_with_tools(provider.clone(), bus, Arc::new(EchoTool::new()));

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage {
                text: "leia".into(),
            })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        match rx.recv().await.unwrap() {
            Event::ToolStarted {
                call_id,
                name,
                summary,
                ..
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(name, "echo");
                assert_eq!(summary, "{\"n\":1}");
            }
            other => panic!("esperava ToolStarted, veio {other:?}"),
        }
        assert!(matches!(
            rx.recv().await.unwrap(),
            Event::ToolFinished { call_id, ok: true, .. } if call_id == "c1"
        ));
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::Token {
                request_id,
                text: "fim".into()
            }
        );
        assert_eq!(
            rx.recv().await.unwrap(),
            Event::StreamFinished {
                request_id,
                prompt_tokens: None,
                cached_tokens: None,
                completion_tokens: None,
            }
        );

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 4);
        assert_eq!(history[1].role, Role::Assistant);
        assert_eq!(history[1].tool_calls.len(), 1);
        assert_eq!(history[2].role, Role::Tool);
        assert_eq!(history[2].tool_call_id.as_deref(), Some("c1"));
        assert!(history[2].content.starts_with("eco:"));
        assert_eq!(history[3].content, "fim");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1]
                .messages
                .iter()
                .any(|message| message.role == Role::Tool)
        );
    }

    #[tokio::test]
    async fn the_active_cell_tracks_the_turn_request_id() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![vec![text_event("oi")]]));
        let cell = Arc::new(AtomicU64::new(0));
        let app =
            app_with_tools(provider, bus, Arc::new(EchoTool::new())).with_active_cell(cell.clone());

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage { text: "oi".into() })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        // O executor SDD lê esta célula para publicar no turno correto.
        assert_eq!(cell.load(Ordering::SeqCst), request_id);

        wait_for_end(&mut rx).await;
        assert_eq!(cell.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn multiple_tool_calls_run_in_order() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![
                tool_call("c1", "echo", "{\"n\":1}"),
                tool_call("c2", "echo", "{\"n\":2}"),
            ])],
            vec![text_event("fim")],
        ]));
        let app = app_with_tools(provider, bus, Arc::new(EchoTool::new()));

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history[2].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(history[3].tool_call_id.as_deref(), Some("c2"));
    }

    #[tokio::test]
    async fn malformed_arguments_do_not_invoke_the_tool() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call("c1", "echo", "{")])],
            vec![text_event("fim")],
        ]));
        let tool = Arc::new(EchoTool::new());
        let app = app_with_tools(provider, bus, tool.clone());

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();

        wait_for_end(&mut rx).await;
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert!(history[2].content.contains("argumento inválido"));
    }

    #[tokio::test]
    async fn unknown_tool_returns_an_explicit_tool_message() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call("c1", "nope", "{}")])],
            vec![text_event("fim")],
        ]));
        let app = app_with_tools(provider, bus, Arc::new(EchoTool::new()));

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();

        wait_for_end(&mut rx).await;
        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert!(history[2].content.contains("tool desconhecida"));
    }

    #[tokio::test]
    async fn app_runs_the_real_read_tool_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.rs"),
            "pub fn verify_token(raw: &str) -> bool {\n    !raw.is_empty()\n}\n",
        )
        .unwrap();

        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call(
                "c1",
                "read",
                "{\"path\":\"auth.rs\",\"symbol\":\"verify_token\"}",
            )])],
            vec![text_event("li")],
        ]));
        let mut tools = ToolRegistry::new();
        tupi_tools::register(dir.path().to_path_buf(), &mut tools);
        let app = App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        );

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history[2].role, Role::Tool);
        assert!(
            history[2].content.contains("!raw.is_empty()"),
            "{:?}",
            history[2]
        );
    }

    #[tokio::test]
    async fn app_runs_the_real_lookup_tool_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.rs"),
            "pub fn verify_token(raw: &str) -> bool {\n    !raw.is_empty()\n}\n",
        )
        .unwrap();

        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call(
                "c1",
                "lookup",
                r#"{"ops":[{"kind":"semantic","query":"onde o token é validado"}]}"#,
            )])],
            vec![text_event("li")],
        ]));
        let mut tools = ToolRegistry::new();
        tupi_tools::register(dir.path().to_path_buf(), &mut tools);
        let app = App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        );

        app.handle(Command::SendMessage {
            text: "procure".into(),
        })
        .await
        .unwrap();

        let mut summary = None;
        loop {
            match rx.recv().await.unwrap() {
                Event::ToolStarted { summary: value, .. } => summary = Some(value),
                Event::StreamFinished { .. } => break,
                Event::StreamFailed { message, .. } => panic!("stream falhou: {message}"),
                _ => {}
            }
        }

        assert!(
            summary
                .as_deref()
                .is_some_and(|value| value.contains("semantic")),
            "{summary:?}"
        );
        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history[2].role, Role::Tool);
        assert!(
            history[2].content.contains("verify_token"),
            "{:?}",
            history[2]
        );
        assert!(
            history[2].content.contains("!raw.is_empty()"),
            "{:?}",
            history[2]
        );
    }

    #[tokio::test]
    async fn app_runs_edit_then_read_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.rs");
        let content = "pub fn verify_token(raw: &str) -> bool {\n    !raw.is_empty()\n}\n";
        std::fs::write(&path, content).unwrap();
        let hash = blake3::hash(content.as_bytes()).to_hex()[..12].to_string();

        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call(
                "c1",
                "edit",
                &serde_json::json!({
                    "path": "auth.rs",
                    "symbol": "verify_token",
                    "expected_hash": hash,
                    "new_body": "{\n    raw.len() > 3\n}"
                })
                .to_string(),
            )])],
            vec![calls_event(vec![tool_call(
                "c2",
                "read",
                "{\"path\":\"auth.rs\",\"symbol\":\"verify_token\"}",
            )])],
            vec![text_event("ok")],
        ]));
        let mut tools = ToolRegistry::new();
        tupi_tools::register(dir.path().to_path_buf(), &mut tools);
        let app = App::with_tools(
            registry(provider),
            "scripted",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        );

        app.handle(Command::SendMessage {
            text: "edite".into(),
        })
        .await
        .unwrap();

        let mut summaries = Vec::new();
        loop {
            match rx.recv().await.unwrap() {
                Event::ToolStarted { summary, .. } => summaries.push(summary),
                Event::StreamFinished { .. } => break,
                Event::StreamFailed { message, .. } => panic!("stream falhou: {message}"),
                _ => {}
            }
        }

        assert!(
            summaries
                .iter()
                .any(|summary| summary.contains("symbol=verify_token")),
            "{summaries:?}"
        );

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history[2].role, Role::Tool);
        assert!(history[2].content.contains("editado"), "{:?}", history[2]);
        assert_eq!(history[4].role, Role::Tool);
        assert!(
            history[4].content.contains("raw.len() > 3"),
            "{:?}",
            history[4]
        );
        assert!(
            !history[4].content.contains("!raw.is_empty()"),
            "{:?}",
            history[4]
        );
    }

    struct SlowTool;

    impl Tool for SlowTool {
        fn effect(&self, _: &serde_json::Value) -> tupi_kernel::Effect {
            tupi_kernel::Effect::ReadOnly
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo".into(),
                description: "demora".into(),
                schema: serde_json::json!({"type": "object"}),
            }
        }

        fn call(&self, _arguments: serde_json::Value) -> Result<String, ToolError> {
            std::thread::sleep(std::time::Duration::from_millis(50));
            Ok("lento".into())
        }
    }

    #[tokio::test]
    async fn stream_error_after_tool_calls_closes_pending_calls() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![vec![
            calls_event(vec![tool_call("c1", "echo", "{}")]),
            Err(ProviderError::Network("caiu".into())),
        ]]));
        let app = app_with_tools(provider, bus, Arc::new(EchoTool::new()));

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 3);
        assert_eq!(history[1].tool_calls.len(), 1);
        assert_eq!(history[2].role, Role::Tool);
        assert_eq!(history[2].tool_call_id.as_deref(), Some("c1"));
        assert!(history[2].content.contains("interrompido"));
    }

    #[tokio::test]
    async fn cancel_during_tool_execution_closes_every_pending_call() {
        let _ = SlowTool;
        let finished = Arc::new(AtomicBool::new(false));
        let started = Arc::new(tokio::sync::Notify::new());
        struct TrackedSlowTool(Arc<AtomicBool>, Arc<tokio::sync::Notify>);
        impl Tool for TrackedSlowTool {
            fn effect(&self, _: &serde_json::Value) -> tupi_kernel::Effect {
                tupi_kernel::Effect::ReadOnly
            }

            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "echo".to_string(),
                    description: "demora".to_string(),
                    schema: serde_json::json!({"type": "object"}),
                }
            }
            fn call(&self, _arguments: serde_json::Value) -> Result<String, ToolError> {
                self.1.notify_one();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !tupi_kernel::is_tool_cancelled() {
                    assert!(std::time::Instant::now() < deadline, "a tool não recebeu cancelamento");
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                self.0.store(true, Ordering::SeqCst);
                Ok("cancelada".to_string())
            }
        }

        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![
                tool_call("c1", "echo", "{}"),
                tool_call("c2", "echo", "{}"),
            ])],
            vec![text_event("depois")],
        ]));
        let app = app_with_tools(
            provider,
            bus,
            Arc::new(TrackedSlowTool(Arc::clone(&finished), Arc::clone(&started))),
        );

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage {
                text: "leia".into(),
            })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        // No lote paralelo, os eventos públicos seguem a ordem de consumo.
        // Espere pela entrada real no worker, não pelo evento pós-prefetch.
        tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
            .await
            .expect("nenhuma tool começou a execução");

        let outcome = app
            .handle(Command::CancelStream { request_id })
            .await
            .unwrap();
        assert_eq!(outcome, CommandOutcome::Cancelled);
        assert!(
            finished.load(Ordering::SeqCst),
            "cancel returned while the blocking tool thread from the cancelled turn was still running!"
        );
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        let tool_ids: Vec<&str> = history
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.tool_call_id.as_deref())
            .collect();
        assert_eq!(tool_ids, vec!["c1", "c2"]);
        assert_eq!(history[1].tool_calls.len(), 2);

        // O histórico está consistente: um novo turno é aceito e completa.
        let CommandOutcome::Started { .. } = app
            .handle(Command::SendMessage {
                text: "de novo".into(),
            })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };
        wait_for_end(&mut rx).await;

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.last().unwrap().content, "depois");
    }

    struct LoopingProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for LoopingProvider {
        fn id(&self) -> &str {
            "looping"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let items = vec![calls_event(vec![tool_call(&format!("c{n}"), "echo", "{}")])];
            Ok(Box::pin(futures_util::stream::iter(items)))
        }
    }

    #[tokio::test]
    async fn the_step_limit_finishes_with_a_final_synthesis_instead_of_failing() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(LoopingProvider {
            calls: AtomicUsize::new(0),
        });
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(EchoTool::new()));
        let app = App::with_tools(
            registry(provider),
            "looping",
            "modelo".into(),
            bus,
            None,
            tools,
            String::new(),
        );

        let CommandOutcome::Started { request_id } = app
            .handle(Command::SendMessage {
                text: "leia".into(),
            })
            .await
            .unwrap()
        else {
            panic!("esperava Started");
        };

        let mut finished = false;
        for _ in 0..(MAX_TOOL_STEPS * 2 + 4) {
            match rx.recv().await.unwrap() {
                Event::StreamFinished { .. } => {
                    finished = true;
                    break;
                }
                Event::StreamFailed { message, .. } => panic!("não esperava falha: {message}"),
                _ => {}
            }
        }
        assert!(finished, "esperava StreamFinished no limite de passos");

        let QueryResult::History(history) = app.query(Query::History).await.unwrap() else {
            panic!("esperava History");
        };
        assert_eq!(history.len(), 1 + (MAX_TOOL_STEPS - 1) * 2);
        assert!(
            history
                .iter()
                .all(|message| !message.content.contains("limite de passos"))
        );
        let _ = request_id;
    }

    fn usage_event(tokens: u64) -> Result<ProviderEvent, ProviderError> {
        Ok(ProviderEvent::Usage {
            prompt_tokens: None,
            cached_tokens: None,
            completion_tokens: Some(tokens),
        })
    }

    #[tokio::test]
    async fn usage_from_every_step_is_summed() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                text_event("vou ler"),
                usage_event(10),
                calls_event(vec![tool_call("c1", "echo", "{\"n\":1}")]),
            ],
            vec![text_event("fim"), usage_event(5)],
        ]));
        let app = app_with_tools(provider, bus, Arc::new(EchoTool::new()));

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();

        let mut total = None;
        for _ in 0..32 {
            if let Event::StreamFinished {
                completion_tokens, ..
            } = rx.recv().await.unwrap()
            {
                total = completion_tokens;
                break;
            }
        }

        assert_eq!(total, Some(15));
    }

    fn prompt_usage(prompt: u64, cached: u64) -> Result<ProviderEvent, ProviderError> {
        Ok(ProviderEvent::Usage {
            prompt_tokens: Some(prompt),
            cached_tokens: Some(cached),
            completion_tokens: Some(1),
        })
    }

    #[tokio::test]
    async fn prompt_and_cached_tokens_are_summed_across_steps() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                text_event("vou ler"),
                prompt_usage(1_000, 800),
                calls_event(vec![tool_call("c1", "echo", "{\"n\":1}")]),
            ],
            vec![text_event("fim"), prompt_usage(1_200, 900)],
        ]));
        let app = app_with_tools(provider, bus, Arc::new(EchoTool::new()));

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();

        let mut usage = None;
        for _ in 0..32 {
            if let Event::StreamFinished {
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                ..
            } = rx.recv().await.unwrap()
            {
                usage = Some((prompt_tokens, cached_tokens, completion_tokens));
                break;
            }
        }

        assert_eq!(usage, Some((Some(2_200), Some(1_700), Some(2))));
    }

    #[tokio::test]
    async fn context_updated_reports_latest_step_occupancy_not_cumulative_sum() {
        let bus = EventBus::new(32);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                text_event("vou ler"),
                prompt_usage(1_000, 800),
                calls_event(vec![tool_call("c1", "echo", "{\"n\":1}")]),
            ],
            vec![text_event("fim"), prompt_usage(1_200, 900)],
        ]));
        let app =
            app_with_tools(provider, bus, Arc::new(EchoTool::new())).with_context_budget(32_000);

        app.handle(Command::SendMessage {
            text: "leia".into(),
        })
        .await
        .unwrap();

        let mut updates = Vec::new();
        for _ in 0..32 {
            match rx.recv().await.unwrap() {
                Event::ContextUpdated { tokens, budget, .. } => {
                    updates.push((tokens, budget));
                }
                Event::StreamFinished { .. } => break,
                _ => {}
            }
        }

        assert_eq!(updates, vec![(1_001, 32_000), (1_201, 32_000)]);
    }

    #[tokio::test]
    async fn a_tight_context_budget_trims_the_history_and_reports_it() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![text_event("ok")],
            vec![text_event("ok")],
        ]));
        let app =
            app_with_tools(provider, bus, Arc::new(EchoTool::new())).with_context_budget(1_000);

        app.handle(Command::SendMessage {
            text: "a ".repeat(3_000),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        app.handle(Command::SendMessage {
            text: "b ".repeat(3_000),
        })
        .await
        .unwrap();

        let mut omitted = None;
        for _ in 0..64 {
            match rx.recv().await.unwrap() {
                Event::ContextTrimmed { omitted_units, .. } => {
                    omitted = Some(omitted_units);
                    break;
                }
                Event::StreamFinished { .. } => break,
                _ => {}
            }
        }

        assert!(omitted.unwrap_or(0) >= 1, "esperava o histórico podado");
    }

    fn history_with_user_turns(turns: usize, words: usize) -> Vec<Message> {
        (0..turns)
            .map(|turn| Message::new(Role::User, format!("turno {turn} {}", "a ".repeat(words))))
            .collect()
    }

    #[test]
    fn fixed_tokens_are_subtracted_from_the_message_budget() {
        let messages = history_with_user_turns(6, 2_000);
        let plan = plan_context(&messages, 5_000, 5_000, 3, 2_000);

        assert_eq!(plan.budget, 3_000);
        assert!(
            plan.estimate <= 3_000,
            "estimativa {} passou do teto de mensagens",
            plan.estimate
        );
    }

    #[test]
    fn the_fixed_tokens_total_adds_every_non_prunable_part() {
        let fixed = StepFixedTokens {
            tool_schema: 10_613,
            memory: 900,
            manifest: 400,
            prefix: 6_500,
            warning: 120,
        };

        assert_eq!(fixed.total(), 10_613 + 900 + 400 + 6_500 + 120);
        assert_eq!(StepFixedTokens::default().total(), 0);
    }

    #[test]
    fn the_configured_target_wins_over_the_default_two_fifths() {
        let messages = history_with_user_turns(6, 4_000);
        let plan = plan_context(&messages, 10_000, 2_000, 3, 0);

        assert_eq!(plan.budget, 2_000);
    }

    #[test]
    fn zero_target_falls_back_to_two_fifths_of_the_message_budget() {
        let messages = history_with_user_turns(6, 4_000);
        let plan = plan_context(&messages, 10_000, 0, 3, 2_000);

        assert_eq!(plan.budget, 3_200);
    }

    #[test]
    fn the_configured_recent_results_are_forwarded_to_the_plan() {
        let mut messages = history_with_user_turns(2, 4_000);
        messages.push(Message::tool("c1", "x".repeat(16_000)));
        messages.push(Message::new(Role::User, "depois ".repeat(4_000)));

        let plan = plan_context(&messages, 500, 0, 0, 0);

        assert_eq!(plan.shrunk_results, 1);
    }

    /// Duas leituras idênticas (mesmo `(path, blake3)`) viram um ponteiro
    /// interno: o corpo continua no contexto, então não há corte a anunciar.
    /// Replanejar o histórico já deduplicado não reporta nada de novo — o mesmo
    /// contrato de `replanning_already_shrunk_history_...` no domínio.
    #[test]
    fn a_deduplicated_history_does_not_emit_a_false_cut_event() {
        let body = "let x = 1;\n".repeat(2_000);
        let read = |id: &str| {
            Message::tool(
                id,
                format!("### `src/a.rs` — 12 linhas · blake3 `aaaa1111`\n\n```\n{body}```\n"),
            )
        };
        let messages = vec![
            Message::new(Role::User, "leia o mesmo arquivo duas vezes"),
            Message::assistant("lendo"),
            read("c1"),
            Message::assistant("de novo"),
            read("c2"),
        ];

        let first = plan_context(&messages, 8_000, 4_000, 3, 0);
        assert_eq!(first.deduped_results, 1);
        assert_eq!(first.shrunk_results, 0);
        assert_eq!(first.omitted_units, 0);
        assert!(first.trimmed(), "o histórico mudou: precisa ser regravado");
        assert!(!first.cut(), "dedup não é corte: nada saiu do contexto");

        let second = plan_context(&first.messages, 8_000, 4_000, 3, 0);
        assert_eq!(second.deduped_results, 0);
        assert!(!second.trimmed());
        assert!(!second.cut(), "histórico já deduplicado não gera evento");
    }

    #[test]
    fn a_tool_spec_costs_more_than_its_name() {
        let spec = ToolSpec {
            name: "read".to_string(),
            description: "palavra ".repeat(100),
            schema: serde_json::json!({"type": "object"}),
        };

        assert!(tool_spec_tokens(&[spec]) >= 100);
    }

    #[tokio::test]
    async fn the_step_limit_forces_a_synthesis_without_tools() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call("c1", "echo", "{}")])],
            vec![calls_event(vec![tool_call("c2", "echo", "{}")])],
            vec![text_event("síntese final")],
        ]));
        let app =
            app_with_tools(provider.clone(), bus, Arc::new(EchoTool::new())).with_max_tool_steps(3);

        app.handle(Command::SendMessage {
            text: "investigue".into(),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(!requests[0].tools.is_empty());
        assert!(!requests[1].tools.is_empty());
        assert!(
            requests[2].tools.is_empty(),
            "a última chamada deve ser sem tools"
        );
        drop(requests);

        assert!(
            app.session()
                .messages
                .iter()
                .any(|message| message.content.contains("síntese final"))
        );
    }

    #[tokio::test]
    async fn the_model_is_warned_before_the_hard_step_limit() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![calls_event(vec![tool_call("c1", "echo", "{}")])],
            vec![calls_event(vec![tool_call("c2", "echo", "{}")])],
            vec![calls_event(vec![tool_call("c3", "echo", "{}")])],
            vec![calls_event(vec![tool_call("c4", "echo", "{}")])],
            vec![text_event("fim")],
        ]));
        let app =
            app_with_tools(provider.clone(), bus, Arc::new(EchoTool::new())).with_max_tool_steps(5);

        app.handle(Command::SendMessage {
            text: "investigue".into(),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert!(
            !requests[1]
                .messages
                .iter()
                .any(|message| message.content.contains("Freio de passos"))
        );
        assert!(
            requests[2]
                .messages
                .iter()
                .any(|message| message.content.contains("restam 2 de 5"))
        );
        assert!(
            requests[4]
                .messages
                .iter()
                .any(|message| message.content.contains("última chamada"))
        );
        let last_msg = requests[2].messages.last().unwrap();
        assert_eq!(last_msg.role, Role::System);
        assert!(
            last_msg.content.contains("Freio de passos"),
            "o aviso deve ficar no fim da lista de mensagens para preservar o KV-cache do histórico"
        );
    }

    #[tokio::test]
    async fn amortized_trim_persists_in_session_so_next_turn_is_append_only() {
        let bus = EventBus::new(64);
        let mut rx = bus.subscribe();
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![text_event("ok 1")],
            vec![text_event("ok 2")],
            vec![text_event("ok 3")],
        ]));
        let app = app_with_tools(provider.clone(), bus, Arc::new(EchoTool::new()))
            .with_context_budget(2_000);

        app.handle(Command::SendMessage {
            text: "a ".repeat(800),
        })
        .await
        .unwrap();
        wait_for_end(&mut rx).await;

        app.handle(Command::SendMessage {
            text: "b ".repeat(1_400),
        })
        .await
        .unwrap();
        let mut trimmed_turn_2 = false;
        loop {
            match rx.recv().await.unwrap() {
                Event::ContextTrimmed { .. } => trimmed_turn_2 = true,
                Event::StreamFinished { .. } => break,
                _ => {}
            }
        }
        assert!(trimmed_turn_2, "turn 2 should trigger amortized trim");

        app.handle(Command::SendMessage {
            text: "c ".repeat(50),
        })
        .await
        .unwrap();
        let mut trimmed_turn_3 = false;
        loop {
            match rx.recv().await.unwrap() {
                Event::ContextTrimmed { .. } => trimmed_turn_3 = true,
                Event::StreamFinished { .. } => break,
                _ => {}
            }
        }
        assert!(
            !trimmed_turn_3,
            "turn 3 must grow append-only without re-trimming"
        );
    }
    struct PayloadProvider;

    #[async_trait]
    impl Provider for PayloadProvider {
        fn id(&self) -> &str {
            "payload"
        }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_chat(
            &self,
            _request: ChatRequest,
        ) -> Result<ProviderStream, ProviderError> {
            let events =
                futures_util::stream::iter(vec![Ok(ProviderEvent::Text("ok".to_string()))]);
            Ok(Box::pin(events))
        }

        fn last_payload(&self) -> Option<serde_json::Value> {
            Some(serde_json::json!({
                "model": "teste",
                "messages": [{"role": "user", "content": "oi"}],
            }))
        }
    }

    #[tokio::test]
    async fn the_turn_writes_the_last_user_message_and_payload() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_store(
            registry(Arc::new(PayloadProvider)),
            "payload",
            "teste".to_string(),
            bus,
            None,
        )
        .with_debug_dir(dir.path().to_path_buf());

        app.handle(Command::SendMessage { text: "oi".into() })
            .await
            .unwrap();
        wait_for_end(&mut rx).await;

        let text = std::fs::read_to_string(dir.path().join("last-prompt-message.md")).unwrap();
        assert!(text.contains("# Última mensagem do usuário\n\noi"));
        assert!(text.contains("\"model\": \"teste\""));
    }

    #[test]
    fn connect_guard_is_single_flight() {
        let flag = Arc::new(AtomicBool::new(false));

        let first = ConnectGuard::acquire(&flag).expect("primeira conexão");
        assert!(ConnectGuard::acquire(&flag).is_none());
        drop(first);
        assert!(ConnectGuard::acquire(&flag).is_some());
    }

    #[tokio::test]
    async fn an_unknown_connect_provider_keeps_the_current_message() {
        let bus = EventBus::new(4);
        let app = App::with_store(
            registry(Arc::new(FakeProvider { tokens: Vec::new() })),
            "fake",
            "teste".to_string(),
            bus,
            None,
        );

        let error = app
            .handle(Command::Connect {
                provider: "desconhecido".into(),
                api_key: None,
            })
            .await
            .expect_err("id desconhecido não abre fluxo de login");

        match error {
            CommandError::Internal(message) => {
                assert_eq!(message, "provedor desconhecido; use /connect <provedor>");
            }
            _ => panic!("esperava CommandError::Internal"),
        }
    }
}
