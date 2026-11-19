//! Provedor local: modelos Liquid servidos pelo `mistral.rs` no processo.
//!
//! `local/lfm3` carrega uma vez na primeira demanda, com quant escolhido pela
//! memória livre. As outras famílias listam um quant (ex.: `local/lfm2.5-mini-q4`).

#[cfg(feature = "local-mistral")]
use std::collections::HashMap;
#[cfg(feature = "local-mistral")]
use std::path::{Path, PathBuf};
#[cfg(feature = "local-mistral")]
use std::sync::Arc;

#[cfg(feature = "local-mistral")]
use async_trait::async_trait;
#[cfg(feature = "local-mistral")]
use tupi_domain::Role;
#[cfg(any(feature = "local-mistral", test))]
use tupi_domain::{Message, ToolCall};
#[cfg(feature = "local-mistral")]
use tupi_kernel::{ChatRequest, Provider, ProviderError, ProviderEvent, ProviderStream, ToolSpec};

pub const PROVIDER_ID: &str = "local";
/// Família padrão; aceita sem quant e resolve pela memória no primeiro turno.
pub const MODEL_ID: &str = "lfm3";
/// Janela padrão do motor; o GGUF declara 262144, mas o turno orça menos.
pub const CONTEXT_TOKENS: usize = 8192;

/// Janela efetiva do LFM3; `TUPI_LOCAL_CONTEXT` permite testar outro tamanho.
pub fn local_context_tokens() -> usize {
    context_tokens_from(std::env::var("TUPI_LOCAL_CONTEXT").ok().as_deref())
}

fn context_tokens_from(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.trim().parse().ok())
        .filter(|tokens| *tokens > 0)
        .unwrap_or(CONTEXT_TOKENS)
}

/// Limite de saída do chat CUDA; zero significa usar esse padrão.
pub fn cuda_output_limit(max_tokens: usize) -> usize {
    const MAX_OUTPUT_TOKENS: usize = 1024;
    match max_tokens {
        0 => MAX_OUTPUT_TOKENS,
        limit => limit.min(MAX_OUTPUT_TOKENS),
    }
}

/// Janela em que o chat CUDA reserva explicitamente o KV para uma sequência.
pub fn cuda_chat_window() -> Option<usize> {
    cuda_window(
        cfg!(all(
            feature = "local-mistral-cuda",
            not(feature = "local-mistral-metal")
        )),
        local_context_tokens(),
    )
}

fn cuda_window(cuda: bool, tokens: usize) -> Option<usize> {
    cuda.then_some(tokens)
}

#[cfg(test)]
#[test]
fn cuda_reservation_matches_the_chat_window() {
    assert_eq!(cuda_window(true, CONTEXT_TOKENS), Some(8192));
    assert_eq!(cuda_window(false, CONTEXT_TOKENS), None);
    assert_eq!(context_tokens_from(Some("50000")), 50_000);
    assert_eq!(context_tokens_from(Some("0")), CONTEXT_TOKENS);
    assert_eq!(context_tokens_from(None), CONTEXT_TOKENS);
}

const GIB: u64 = 1024 * 1024 * 1024;

/// Quantização GGUF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quant {
    Q8,
    Q6,
    Q5,
    Q4,
}

impl Quant {
    pub fn id(self) -> &'static str {
        match self {
            Quant::Q8 => "q8",
            Quant::Q6 => "q6",
            Quant::Q5 => "q5",
            Quant::Q4 => "q4",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "q8" => Some(Quant::Q8),
            "q6" => Some(Quant::Q6),
            "q5" => Some(Quant::Q5),
            "q4" => Some(Quant::Q4),
            _ => None,
        }
    }
}

/// Família de modelos locais.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// LFM3 1.7B: melhor qualidade, exige mais memória.
    Lfm3,
    /// LFM2.5 1.2B Instruct: pensado para CPU.
    Lfm25,
    /// LFM2.5 350M: último recurso em memória apertada.
    Mini,
}

/// Arquivo publicado no repositório do modelo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub repo: &'static str,
    pub file: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

impl Family {
    pub const ALL: [Family; 3] = [Family::Lfm3, Family::Lfm25, Family::Mini];

    pub fn id(self) -> &'static str {
        match self {
            Family::Lfm3 => "lfm3",
            Family::Lfm25 => "lfm2.5",
            Family::Mini => "lfm2.5-mini",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Family::ALL.into_iter().find(|family| family.id() == id)
    }

    /// Escada da família: o primeiro degrau cuja memória exigida cabe no livre.
    ///
    /// Cada degrau desconta espaço para pesos, contexto e execução. Q8 é o teto.
    fn ladder(self, gpu: bool) -> &'static [(u64, Quant)] {
        const LFM3_GPU: &[(u64, Quant)] = &[
            (9 * GIB / 2, Quant::Q8),
            (4 * GIB, Quant::Q6),
            (7 * GIB / 2, Quant::Q5),
            (3 * GIB, Quant::Q4),
        ];
        const LFM3_CPU: &[(u64, Quant)] = &[
            (8 * GIB, Quant::Q8),
            (6 * GIB, Quant::Q6),
            (4 * GIB, Quant::Q5),
            (3 * GIB, Quant::Q4),
        ];
        const LFM25_GPU: &[(u64, Quant)] = &[
            (8 * GIB / 5, Quant::Q8),
            (9 * GIB / 10, Quant::Q4),
        ];
        const LFM25_CPU: &[(u64, Quant)] = &[(2 * GIB, Quant::Q8), (9 * GIB / 10, Quant::Q4)];
        const MINI_GPU: &[(u64, Quant)] = &[
            (3 * GIB / 5, Quant::Q8),
            (2 * GIB / 5, Quant::Q4),
        ];
        const MINI_CPU: &[(u64, Quant)] = &[(GIB / 2, Quant::Q8), (3 * GIB / 10, Quant::Q4)];
        match (self, gpu) {
            (Family::Lfm3, true) => LFM3_GPU,
            (Family::Lfm3, false) => LFM3_CPU,
            (Family::Lfm25, true) => LFM25_GPU,
            (Family::Lfm25, false) => LFM25_CPU,
            (Family::Mini, true) => MINI_GPU,
            (Family::Mini, false) => MINI_CPU,
        }
    }

    /// Melhor quant que cabe na memória livre.
    pub fn choose(self, available_bytes: Option<u64>, gpu: bool) -> Option<Quant> {
        let bytes = available_bytes?;
        self.ladder(gpu)
            .iter()
            .find(|(required, _)| bytes >= *required)
            .map(|(_, quant)| *quant)
    }

    /// Artefato publicado para a combinação família × quant.
    pub fn artifact(self, quant: Quant) -> Option<Artifact> {
        let artifact = |file, bytes, sha256| Artifact {
            repo: match self {
                Family::Lfm3 => "LiquidAI/LFM3-1.7B-GGUF",
                Family::Lfm25 => "LiquidAI/LFM2.5-1.2B-Instruct-GGUF",
                Family::Mini => "LiquidAI/LFM2.5-350M-GGUF",
            },
            file,
            bytes,
            sha256,
        };
        match (self, quant) {
            (Family::Lfm3, Quant::Q8) => Some(artifact(
                "LFM3-1.7B-Q8_0.gguf",
                1_846_238_496,
                "8f6b24182258205e9e01e21f1f24a1f208c1e8115578825d202ce39976af20b6",
            )),
            (Family::Lfm3, Quant::Q6) => Some(artifact(
                "LFM3-1.7B-Q6_K.gguf",
                1_427_638_304,
                "54e1bd947c77167823d45bf495f1c3e2d226ca7fb242f83cfa141ee3a6ab55c6",
            )),
            (Family::Lfm3, Quant::Q5) => Some(artifact(
                "LFM3-1.7B-Q5_K_M.gguf",
                1_258_663_200,
                "41e51fb0be5f472d323055f2734d986d5a2429570973508fa6322f3f07f6d7f3",
            )),
            (Family::Lfm3, Quant::Q4) => Some(artifact(
                "LFM3-1.7B-Q4_K_M.gguf",
                1_099_627_808,
                "3793e1e6e2266919d6e015287221b41100175a98eddaba92e111aed3b05c93c4",
            )),
            (Family::Lfm25, Quant::Q8) => Some(artifact(
                "LFM2.5-1.2B-Instruct-Q8_0.gguf",
                1_246_253_888,
                "f6b981dcb86917fa463f78a362320bd5e2dc45445df147287eedb85e5a30d26a",
            )),
            (Family::Lfm25, Quant::Q4) => Some(artifact(
                "LFM2.5-1.2B-Instruct-Q4_K_M.gguf",
                730_895_168,
                "b1b3de114215d9507409a662a501a631095a479a419584e8a2ded6304b19b4f5",
            )),
            (Family::Mini, Quant::Q8) => Some(artifact(
                "LFM2.5-350M-Q8_0.gguf",
                379_217_632,
                "be036a757295e550098b85e13f6af2735d0fa73b41e1156a40c7d8e8e32a5766",
            )),
            (Family::Mini, Quant::Q4) => Some(artifact(
                "LFM2.5-350M-Q4_K_M.gguf",
                229_312_224,
                "7e6f72643caafc9a68256686638c4d7916f2cec76d1df478d4c3ddcd95a6aed4",
            )),
            _ => None,
        }
    }

    /// Id publicado no `/models`: família + quant.
    pub fn model_id(self, quant: Quant) -> String {
        format!("{}-{}", self.id(), quant.id())
    }
}

/// Interpreta `lfm3`, `lfm3-q8` ou `lfm2.5-mini-q4`.
pub fn parse_model(id: &str) -> Option<(Family, Option<Quant>)> {
    if let Some((family, quant)) = id.rsplit_once('-')
        && let Some(family) = Family::from_id(family)
        && let Some(quant) = Quant::from_id(quant)
    {
        return Some((family, Some(quant)));
    }
    Family::from_id(id).map(|family| (family, None))
}

/// Melhor modelo que cabe agora, do maior para o menor.
pub fn pick_model(memory: Option<u64>, gpu: bool) -> Option<String> {
    Family::ALL.iter().find_map(|family| {
        family
            .choose(memory, gpu)
            .map(|quant| family.model_id(quant))
    })
}

/// LFM3 sempre usa o alias canônico; a quantização só é escolhida na carga.
pub fn normalize_with(model: &str, memory: Option<u64>, gpu: bool) -> String {
    match parse_model(model) {
        Some((Family::Lfm3, _)) => MODEL_ID.to_owned(),
        Some((family, None)) => family
            .choose(memory, gpu)
            .map_or_else(|| model.to_owned(), |quant| family.model_id(quant)),
        _ => model.to_string(),
    }
}

/// Normaliza o modelo local pela memória real do dispositivo.
pub fn normalize_local_model(model: &str) -> String {
    normalize_with(model, available_memory(), gpu_backend())
}

/// Memória livre disponível para o modelo, em bytes.
///
/// Só consulta a VRAM quando o backend compilado usa GPU; em CPU a medida é a
/// memória do sistema, porque a placa não é usada.
pub fn available_memory() -> Option<u64> {
    #[cfg(feature = "local-mistral-cuda")]
    if let Some(bytes) = nvidia_free_bytes() {
        return Some(bytes);
    }
    system_free_bytes()
}

fn system_free_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

#[cfg(feature = "local-mistral-cuda")]
fn nvidia_free_bytes() -> Option<u64> {
    let output = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mib: u64 = text.lines().next()?.trim().parse().ok()?;
    Some(mib * 1024 * 1024)
}

/// `true` quando o build trouxe um backend de GPU para o mistral.rs.
pub const fn gpu_backend() -> bool {
    cfg!(any(
        feature = "local-mistral-cuda",
        feature = "local-mistral-metal"
    ))
}

/// Renderiza um valor de argumento no formato de parâmetro do template LFM3.
#[cfg(any(feature = "local-mistral", test))]
fn render_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Renderiza a chamada de ferramenta do assistente como o template LFM3 espera.
///
/// `RequestBuilder::add_message_with_tool_call` envia os argumentos como string
/// JSON, e o template recusa exatamente isso. Renderizar o bloco no corpo da
/// mensagem mantém os argumentos como valores e produz o mesmo texto que o
/// template geraria.
#[cfg(any(feature = "local-mistral", test))]
fn render_tool_call(call: &ToolCall) -> String {
    let mut out = String::from("<tool_call>\n<function=");
    out.push_str(&call.name);
    out.push_str(">\n");
    if let Ok(serde_json::Value::Object(map)) =
        serde_json::from_str::<serde_json::Value>(&call.arguments)
    {
        for (name, value) in map {
            out.push_str("<parameter=");
            out.push_str(&name);
            out.push_str(">\n");
            out.push_str(&render_value(&value));
            out.push_str("\n</parameter>\n");
        }
    }
    out.push_str("</function>\n</tool_call>");
    out
}

#[cfg(any(feature = "local-mistral", test))]
fn assistant_content(message: &Message) -> String {
    let mut out = message.content.clone();
    for call in &message.tool_calls {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&render_tool_call(call));
    }
    out
}

/// Traduz a escada de raciocínio para o campo do modelo.
///
/// `Auto` é "não manda nada": vale o padrão do template. `Off` desliga e os
/// demais níveis ligam o raciocínio.
#[cfg(any(feature = "local-mistral", test))]
fn thinking_enabled(thinking: Option<tupi_domain::ThinkingMode>) -> Option<bool> {
    thinking.map(|mode| mode != tupi_domain::ThinkingMode::Off)
}

#[cfg(feature = "local-mistral")]
fn to_tool_spec(spec: &ToolSpec) -> mistralrs::Tool {
    let parameters = spec.schema.as_object().cloned().map(|object| {
        object
            .into_iter()
            .collect::<HashMap<String, serde_json::Value>>()
    });
    mistralrs::Tool {
        tp: mistralrs::ToolType::Function,
        function: mistralrs::Function {
            name: spec.name.clone(),
            description: Some(spec.description.clone()),
            parameters,
            strict: None,
        },
    }
}

#[cfg(feature = "local-mistral")]
fn build_request(request: &ChatRequest) -> mistralrs::RequestBuilder {
    let mut builder = mistralrs::RequestBuilder::new();
    for message in &request.messages {
        builder = match message.role {
            Role::System => {
                builder.add_message(mistralrs::TextMessageRole::System, &message.content)
            }
            Role::User => builder.add_message(mistralrs::TextMessageRole::User, &message.content),
            Role::Assistant => builder.add_message(
                mistralrs::TextMessageRole::Assistant,
                assistant_content(message),
            ),
            Role::Tool => builder.add_tool_message(
                &message.content,
                message.tool_call_id.clone().unwrap_or_default(),
            ),
        };
    }
    if !request.tools.is_empty() {
        let tools = request.tools.iter().map(to_tool_spec).collect();
        builder = builder
            .set_tools(tools)
            .set_tool_choice(mistralrs::ToolChoice::Auto);
    }
    if cuda_chat_window().is_some() {
        builder = builder.set_sampler_max_len(cuda_output_limit(request.max_tokens.unwrap_or(0)));
    } else if let Some(max_tokens) = request.max_tokens {
        builder = builder.set_sampler_max_len(max_tokens);
    }
    if let Some(enable) = thinking_enabled(request.thinking) {
        builder = builder.enable_thinking(enable);
    }
    builder
}

#[cfg(feature = "local-mistral")]
fn protocol(message: impl ToString) -> ProviderError {
    ProviderError::Protocol(message.to_string())
}

/// Caminho local do artefato, sem baixar nada.
#[cfg(feature = "local-mistral")]
pub fn artifact_path(base: &Path, artifact: Artifact) -> PathBuf {
    base.join("models").join(artifact.repo).join(artifact.file)
}

#[cfg(feature = "local-mistral")]
fn verify(path: &Path, expected: &str) -> bool {
    use sha2::{Digest, Sha256};

    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return false,
        }
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex == expected
}

/// Percentual já baixado; `total` desconhecido conta como 0%.
#[cfg(any(feature = "local-mistral", test))]
fn downloaded_percent(done: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    (done.saturating_mul(100) / total).min(100) as u8
}

/// Texto do aviso de download, em MB inteiros.
#[cfg(any(feature = "local-mistral", test))]
fn download_notice(file: &str, done: u64, total: u64) -> String {
    format!(
        "baixando {file}: {}% ({} MB de {} MB)",
        downloaded_percent(done, total),
        done / (1024 * 1024),
        total / (1024 * 1024)
    )
}

#[cfg(feature = "local-mistral")]
async fn ensure_artifact(
    base: &Path,
    artifact: Artifact,
    tx: &tokio::sync::mpsc::Sender<Result<ProviderEvent, ProviderError>>,
) -> Result<PathBuf, ProviderError> {
    let target = artifact_path(base, artifact);
    if target.exists() && verify(&target, artifact.sha256) {
        return Ok(target);
    }
    let _ = tx
        .send(Ok(ProviderEvent::Notice(format!(
            "iniciando download de {} ({} MB)",
            artifact.file,
            artifact.bytes / (1024 * 1024)
        ))))
        .await;
    if let Some(dir) = target.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|error| protocol(format!("diretório do modelo: {error}")))?;
    }
    let tmp = target.with_extension("gguf.part");
    let url = format!(
        "https://huggingface.co/{}/resolve/main/{}",
        artifact.repo, artifact.file
    );
    let mut response = reqwest::get(&url)
        .await
        .map_err(|error| ProviderError::Network(error.to_string()))?
        .error_for_status()
        .map_err(|error| ProviderError::Network(error.to_string()))?;
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|error| protocol(format!("arquivo temporário: {error}")))?;
    use tokio::io::AsyncWriteExt;
    let mut downloaded = 0u64;
    let mut bucket = 0u8;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ProviderError::Network(error.to_string()))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|error| protocol(format!("download do modelo: {error}")))?;
        downloaded += chunk.len() as u64;
        let next = downloaded_percent(downloaded, artifact.bytes) / 5;
        if next > bucket {
            bucket = next;
            let _ = tx
                .send(Ok(ProviderEvent::Notice(download_notice(
                    artifact.file,
                    downloaded,
                    artifact.bytes,
                ))))
                .await;
        }
    }
    file.flush()
        .await
        .map_err(|error| protocol(format!("download do modelo: {error}")))?;
    drop(file);
    let size = std::fs::metadata(&tmp).map(|meta| meta.len()).unwrap_or(0);
    if size != artifact.bytes {
        let _ = std::fs::remove_file(&tmp);
        return Err(protocol(format!(
            "tamanho inesperado em {}: esperado {}, veio {}",
            artifact.file, artifact.bytes, size
        )));
    }
    if !verify(&tmp, artifact.sha256) {
        let _ = std::fs::remove_file(&tmp);
        return Err(protocol(format!("checksum inválido em {}", artifact.file)));
    }
    std::fs::rename(&tmp, &target)
        .map_err(|error| protocol(format!("instalação do modelo: {error}")))?;
    Ok(target)
}

/// Mensagem de recusa com números reais e o caminho de saída.
fn no_memory_message(model: &str, memory: Option<u64>) -> String {
    match memory {
        Some(bytes) => format!(
            "{model} não cabe: {} MiB livres; escolha um modelo menor em /models",
            bytes / (1024 * 1024)
        ),
        None => format!(
            "memória do dispositivo ilegível; escolha um modelo explícito em /models ({model})"
        ),
    }
}

/// Provedor local. Pesos carregados na primeira requisição e reutilizados.
#[cfg(feature = "local-mistral")]
pub struct LocalProvider {
    base: PathBuf,
    model: Arc<tokio::sync::Mutex<Option<(String, Arc<mistralrs::Model>)>>>,
}

#[cfg(feature = "local-mistral")]
impl LocalProvider {
    pub fn new() -> Self {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".tupi"))
            .unwrap_or_else(|| PathBuf::from(".tupi"));
        Self::with_base(base)
    }

    pub fn with_base(base: PathBuf) -> Self {
        Self {
            base,
            model: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Resolve o modelo pedido; um id sem quant usa o melhor que cabe agora.
    fn resolve(&self, model: &str) -> Result<Artifact, ProviderError> {
        let (family, quant) = parse_model(model)
            .ok_or_else(|| protocol(format!("modelo local desconhecido: {model}")))?;
        let quant = match quant {
            Some(quant) => quant,
            None => {
                let memory = available_memory();
                family
                    .choose(memory, gpu_backend())
                    .ok_or_else(|| protocol(no_memory_message(model, memory)))?
            }
        };
        family
            .artifact(quant)
            .ok_or_else(|| protocol(format!("{model} não tem artefato para {}", quant.id())))
    }
}

#[cfg(any(feature = "local-mistral", test))]
struct Lfm3Runtime<T>(tokio::sync::OnceCell<Result<std::sync::Arc<T>, String>>);

#[cfg(any(feature = "local-mistral", test))]
impl<T> Lfm3Runtime<T> {
    const fn new() -> Self {
        Self(tokio::sync::OnceCell::const_new())
    }

    async fn load<F, Fut>(&self, load: F) -> &Result<std::sync::Arc<T>, String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<std::sync::Arc<T>, String>>,
    {
        self.0.get_or_init(load).await
    }
}

#[cfg(feature = "local-mistral")]
static LFM3: Lfm3Runtime<mistralrs::Model> = Lfm3Runtime::new();

/// Cache substituível para famílias que não são LFM3.
#[cfg(feature = "local-mistral")]
async fn load_model(
    base: &Path,
    artifact: Artifact,
    cache: &tokio::sync::Mutex<Option<(String, Arc<mistralrs::Model>)>>,
    tx: &tokio::sync::mpsc::Sender<Result<ProviderEvent, ProviderError>>,
) -> Result<Arc<mistralrs::Model>, ProviderError> {
    let mut guard = cache.lock().await;
    if let Some((file, model)) = guard.as_ref()
        && file == artifact.file
    {
        return Ok(Arc::clone(model));
    }
    let model = build_model(base, artifact, tx).await?;
    *guard = Some((artifact.file.to_string(), Arc::clone(&model)));
    Ok(model)
}

#[cfg(feature = "local-mistral")]
async fn build_model(
    base: &Path,
    artifact: Artifact,
    tx: &tokio::sync::mpsc::Sender<Result<ProviderEvent, ProviderError>>,
) -> Result<Arc<mistralrs::Model>, ProviderError> {
    tracing::info!(
        artifact = artifact.file,
        gpu = gpu_backend(),
        "artefato do modelo local selecionado"
    );
    let path = ensure_artifact(base, artifact, tx).await?;
    let _ = tx
        .send(Ok(ProviderEvent::Notice(format!(
            "carregando {}…",
            artifact.file
        ))))
        .await;
    let dir = path
        .parent()
        .ok_or_else(|| protocol("caminho do modelo sem diretório"))?;
    let file = path
        .file_name()
        .ok_or_else(|| protocol("caminho do modelo sem arquivo"))?
        .to_string_lossy()
        .to_string();
    let builder = mistralrs::GgufModelBuilder::new(dir.to_string_lossy().to_string(), vec![file])
        .with_max_model_len(local_context_tokens())
        .with_max_num_seqs(1);
    let builder = if let Some(tokens) = cuda_chat_window() {
        builder.with_memory_goal(mistralrs::MemoryGoal::KvTokens(tokens))
    } else {
        builder
    };
    let model = builder
        .build()
        .await
        .map_err(|error| protocol(format!("carga do modelo local: {error}")))?;
    Ok(Arc::new(model))
}

#[cfg(feature = "local-mistral")]
impl Default for LocalProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "local-mistral")]
#[async_trait]
impl Provider for LocalProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let memory = available_memory();
        let gpu = gpu_backend();
        Ok(Family::ALL
            .iter()
            .filter_map(|family| {
                if *family == Family::Lfm3 {
                    (LFM3.0.get().is_some_and(Result::is_ok)
                        || family.choose(memory, gpu).is_some())
                    .then(|| MODEL_ID.to_owned())
                } else {
                    family.choose(memory, gpu).map(|quant| family.model_id(quant))
                }
            })
            .collect())
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        let artifact = match parse_model(&request.model) {
            Some((Family::Lfm3, _)) => None,
            _ => Some(self.resolve(&request.model)?),
        };
        let builder = build_request(&request);
        let base = self.base.clone();
        let cache = Arc::clone(&self.model);
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            use mistralrs::Response;

            // Download e carga acontecem aqui, não em `stream_chat`: assim o
            // aviso de progresso chega ao turno antes do primeiro token.
            let loaded = if let Some(artifact) = artifact {
                load_model(&base, artifact, &cache, &tx).await
            } else {
                LFM3.load(|| async {
                    let memory = available_memory();
                    let artifact = Family::Lfm3
                        .choose(memory, gpu_backend())
                        .and_then(|quant| Family::Lfm3.artifact(quant))
                        .ok_or_else(|| no_memory_message(MODEL_ID, memory))?;
                    build_model(&base, artifact, &tx).await.map_err(|error| error.to_string())
                })
                .await
                .as_ref()
                .map(Arc::clone)
                .map_err(|error| protocol(error.clone()))
            };
            let model = match loaded {
                Ok(model) => model,
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                    return;
                }
            };
            let mut stream = match model.stream_chat_request(builder).await {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = tx.send(Err(protocol(error))).await;
                    return;
                }
            };
            let mut started = false;
            let mut finished = false;
            let mut calls: Vec<ToolCall> = Vec::new();
            while let Some(item) = stream.next().await {
                let events: Vec<Result<ProviderEvent, ProviderError>> = match item {
                    Response::Chunk(chunk) => {
                        let mut events = Vec::new();
                        if !started {
                            started = true;
                            events.push(Ok(ProviderEvent::Started));
                        }
                        if let Some(choice) = chunk.choices.first() {
                            if let Some(text) = choice.delta.content.as_ref() {
                                if !text.is_empty() {
                                    events.push(Ok(ProviderEvent::Text(text.clone())));
                                }
                            }
                            if let Some(reasoning) = choice.delta.reasoning_content.as_ref() {
                                if !reasoning.is_empty() {
                                    events.push(Ok(ProviderEvent::Reasoning(reasoning.clone())));
                                }
                            }
                            if let Some(delta_calls) = choice.delta.tool_calls.as_ref() {
                                for call in delta_calls {
                                    let converted = ToolCall {
                                        id: call.id.clone(),
                                        name: call.function.name.clone(),
                                        arguments: call.function.arguments.clone(),
                                    };
                                    match calls
                                        .iter_mut()
                                        .find(|existing| existing.id == converted.id)
                                    {
                                        Some(existing) => *existing = converted,
                                        None => calls.push(converted),
                                    }
                                }
                            }
                            if let Some(reason) = choice.finish_reason.as_ref() {
                                if !calls.is_empty() {
                                    events.push(Ok(ProviderEvent::ToolCalls(std::mem::take(
                                        &mut calls,
                                    ))));
                                }
                                finished = true;
                                events.push(Ok(ProviderEvent::Finished(reason.clone())));
                            }
                        }
                        if let Some(usage) = chunk.usage.as_ref() {
                            events.push(Ok(ProviderEvent::Usage {
                                prompt_tokens: Some(usage.prompt_tokens as u64),
                                cached_tokens: usage
                                    .prompt_tokens_details
                                    .as_ref()
                                    .map(|details| details.cached_tokens as u64),
                                completion_tokens: Some(usage.completion_tokens as u64),
                            }));
                        }
                        events
                    }
                    Response::InternalError(error) | Response::ValidationError(error) => {
                        vec![Err(protocol(error))]
                    }
                    Response::ModelError(message, _) => vec![Err(protocol(message))],
                    _ => Vec::new(),
                };
                for event in events {
                    if tx.send(event).await.is_err() {
                        return;
                    }
                }
            }
            // O stream pode terminar sem `finish_reason`; o turno não pode
            // ficar sem as chamadas coletadas nem sem o encerramento.
            if !calls.is_empty() && tx.send(Ok(ProviderEvent::ToolCalls(calls))).await.is_err() {
                return;
            }
            if !finished {
                let _ = tx
                    .send(Ok(ProviderEvent::Finished("stop".to_string())))
                    .await;
            }
        });
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_lfm3_loads_once_and_shares_failures() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        for fails in [false, true] {
            let runtime = Lfm3Runtime::new();
            let loads = AtomicUsize::new(0);
            let load = || async {
                loads.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                if fails { Err("carga falhou".into()) } else { Ok(std::sync::Arc::new(42)) }
            };
            let (a, b) = tokio::join!(runtime.load(load), runtime.load(load));
            assert_eq!(loads.load(Ordering::SeqCst), 1);
            match (a, b) {
                (Ok(a), Ok(b)) if !fails => assert!(std::sync::Arc::ptr_eq(a, b)),
                (Err(a), Err(b)) if fails => assert_eq!((a.as_str(), b.as_str()), ("carga falhou", "carga falhou")),
                other => panic!("resultado inesperado: {other:?}"),
            }
        }
    }

    #[test]
    fn assistant_tool_call_renders_lfm3_parameter_blocks() {
        let message = Message::assistant_with_calls(
            "",
            vec![ToolCall {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: r#"{"path":"a.rs","lines":3}"#.to_string(),
            }],
        );
        let rendered = assistant_content(&message);
        assert!(rendered.contains("<function=read>"), "{rendered}");
        assert!(
            rendered.contains("<parameter=path>\na.rs\n</parameter>"),
            "{rendered}"
        );
        assert!(
            rendered.contains("<parameter=lines>\n3\n</parameter>"),
            "{rendered}"
        );
    }

    #[test]
    fn thinking_off_disables_reasoning_and_auto_keeps_the_template_default() {
        use tupi_domain::ThinkingMode;
        assert_eq!(thinking_enabled(None), None);
        assert_eq!(thinking_enabled(Some(ThinkingMode::Auto)), Some(true));
        assert_eq!(thinking_enabled(Some(ThinkingMode::Off)), Some(false));
        assert_eq!(thinking_enabled(Some(ThinkingMode::High)), Some(true));
    }

    #[test]
    fn assistant_text_survives_before_the_tool_block() {
        let message = Message::assistant_with_calls(
            "vou ler",
            vec![ToolCall {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            }],
        );
        let rendered = assistant_content(&message);
        assert!(rendered.starts_with("vou ler"), "{rendered}");
        assert!(rendered.contains("<function=read>"), "{rendered}");
    }

    #[test]
    fn download_progress_reports_percent_and_megabytes() {
        assert_eq!(downloaded_percent(0, 100), 0);
        assert_eq!(downloaded_percent(50, 100), 50);
        assert_eq!(downloaded_percent(100, 100), 100);
        assert_eq!(
            downloaded_percent(10, 0),
            0,
            "total desconhecido não divide"
        );
        let notice = download_notice("m.gguf", 64 * 1024 * 1024, 128 * 1024 * 1024);
        assert_eq!(notice, "baixando m.gguf: 50% (64 MB de 128 MB)");
    }

    #[test]
    fn pick_model_chooses_the_largest_fitting_family() {
        assert_eq!(pick_model(Some(8 * GIB), true), Some("lfm3-q8".into()));
        assert_eq!(pick_model(Some(16 * GIB), true), Some("lfm3-q8".into()));
        assert_eq!(pick_model(Some(GIB), true), Some("lfm2.5-q4".into()));
        assert_eq!(pick_model(Some(GIB / 5), false), None);
    }

    #[test]
    fn normalize_keeps_explicit_quant_and_resolves_the_alias() {
        assert_eq!(normalize_with("lfm3-q4", Some(GIB), true), "lfm3");
        assert_eq!(normalize_with("lfm3", Some(GIB), true), "lfm3");
        assert_eq!(normalize_with("lfm3", Some(4 * GIB), false), "lfm3");
        assert_eq!(normalize_with("lfm3", None, true), "lfm3");
    }

    #[test]
    fn refusal_message_names_the_free_memory() {
        let text = no_memory_message("lfm3", Some(1536 * 1024 * 1024));
        assert!(text.contains("1536 MiB"), "{text}");
        assert!(text.contains("/models"), "{text}");
    }

    #[test]
    fn model_ids_parse_family_and_quant() {
        assert_eq!(parse_model("lfm3"), Some((Family::Lfm3, None)));
        assert_eq!(
            parse_model("lfm3-q8"),
            Some((Family::Lfm3, Some(Quant::Q8)))
        );
        assert_eq!(
            parse_model("lfm2.5-mini-q4"),
            Some((Family::Mini, Some(Quant::Q4)))
        );
        assert_eq!(parse_model("gpt-4"), None);
    }
}
