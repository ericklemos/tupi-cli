use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};

use anyhow::Context;
use tupi_app::App;
use tupi_kernel::{CommandBus, EventBus, ProviderRegistry, QueryBus, ToolRegistry};
use tupi_providers::deepseek;
use tupi_tui::run::BusSet;

mod acp_boot;
mod agents_config;
mod config;
mod docs_scaffold;
mod install;
mod lang;
mod local_models;
mod mcp_docs;
mod project_config;
mod prompt_config;
mod startup;
mod startup_target;
mod subagents;
mod telemetry_report;
mod tool_config;

/// Alocador global opcional (feature `mimalloc`). Medido por
/// `crates/tupi/tests/alloc_ab.rs`; sem a feature vale o alocador do sistema.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    struct AgentExecutor {
        store: std::sync::Arc<dyn tupi_tools::sdd::SddStore>,
        app: Arc<OnceLock<Weak<App>>>,
        root: std::path::PathBuf,
        events: tupi_kernel::EventBus,
        agent_tools: std::sync::Arc<dyn Fn() -> tupi_kernel::ToolRegistry + Send + Sync>,
        docs_agent: Option<tupi_app::sdd_run::DocsAgentFactory>,
        max_parallel: usize,
        agent_max_steps: usize,
        max_tokens: usize,
        agent_timeout: std::time::Duration,
        agent_prefix: String,
        repo_key: String,
        active: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl AgentExecutor {
        fn run(&self, plan: &tupi_tools::sdd::SddPlan) -> Result<String, String> {
            let app = self
                .app
                .get()
                .and_then(Weak::upgrade)
                .ok_or_else(|| "executor SDD sem sessão ativa".to_string())?;
            let (provider, model) = app.selected_request_target().map_err(|error| error.to_string())?;
            let request = tupi_app::sdd_api::SddExecRequest {
                root: self.root.clone(),
                store: self.store.clone(),
                repo_key: self.repo_key.clone(),
                tools: (self.agent_tools)(),
                agent_tools: self.agent_tools.clone(),
                docs_agent: self.docs_agent.clone(),
                provider,
                model,
                agent_prefix: self.agent_prefix.clone(),
                max_parallel: self.max_parallel,
                agent_max_steps: self.agent_max_steps,
                max_tokens: self.max_tokens,
                agent_timeout: self.agent_timeout,
                events: self.events.clone(),
                request_id: self.active.load(std::sync::atomic::Ordering::SeqCst),
                // Dentro de um turno, `execute` herda a flag da tool em
                // curso (o ESC); esta só vale fora dele, onde ninguém a aciona.
                cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                in_flight: std::sync::Arc::new(tokio::sync::Notify::new()),
                in_flight_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };
            let outcome = tokio::runtime::Handle::current()
                .block_on(tupi_app::sdd_api::execute(request, &plan.slug));
            if outcome.ok {
                Ok(outcome.report)
            } else {
                Err(outcome.report)
            }
        }
    }

    // `tupi install` responde antes de qualquer inicialização pesada: não
    // exige chave de API, não abre o redb, não baixa modelo e não sobe a TUI.
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(String::as_str) == Some("__mcp-docs") {
        let [root] = &argv[2..] else {
            anyhow::bail!("diretório de documentação ausente");
        };
        let root = std::path::Path::new(root);
        anyhow::ensure!(root.is_absolute(), "diretório de documentação precisa ser absoluto");
        return mcp_docs::serve(&root.canonicalize()?, std::io::stdin().lock(), std::io::stdout().lock());
    }
    if argv.get(1).map(String::as_str) == Some("transcribe") {
        eprintln!(
            "o subcomando `transcribe` foi removido: o whisper.cpp trazia uma segunda cópia do ggml e conflitava com o llama.cpp no binário (docs/decisions/0012-ggml-duplicado.md)"
        );
        std::process::exit(2);
    }
    if let Some(args) = install_args(&argv) {
        install::run(args)?;
        return Ok(());
    }
    // `tupi telemetry` lê o JSONL e responde antes de abrir o redb, pedir chave
    // de API ou subir a TUI: é leitura de relatório, não um turno.
    if let Some(args) = telemetry_report::subcommand(&argv) {
        let default_path = telemetry_default_path(&tool_root()?);
        std::process::exit(telemetry_report::run(args, &default_path)?);
    }

    let cli = parse_cli_options(&argv)?;
    let dotenv_path = dotenvy::dotenv().ok();

    let store_path = data_dir(|key| std::env::var(key).ok()).join("tupi.redb");
    let store = std::sync::Arc::new(tupi_store::Store::open(&store_path).map_err(|error| {
        anyhow::anyhow!(
            "falha ao abrir banco local redb em {}: {error}",
            store_path.display()
        )
    })?);

    let tupi_config_dir = state_dir();
    let opencode_config_dir = data_dir(|key| std::env::var(key).ok())
        .parent()
        .map(|p| p.join("opencode"));

    let mut loaded_from_store = false;
    let antigravity_creds = tupi_app::app::App::load_antigravity_credentials(&store)
        .map(|creds| {
            loaded_from_store = true;
            creds
        })
        .or_else(|| {
            tupi_providers::antigravity::AntigravityCredentials::load_from_dirs(
                &tupi_config_dir,
                opencode_config_dir.as_deref(),
            )
        });

    if !loaded_from_store
        && let Some(creds) = antigravity_creds.as_ref()
        && let Err(error) = tupi_app::app::App::save_antigravity_credentials(&store, creds)
    {
        tracing::warn!(%error, "falha ao migrar credenciais Antigravity para o redb");
    }

    // A credencial do OpenRouter e as demais conexões vivem no redb: o registry
    // precisa estar montado antes de resolver a seleção salva.
    let root = tool_root()?;
    let provider_configs = project_config::read_provider_configs(&root)?;
    let project = startup::load_project_with_docs(&root);
    let events = EventBus::new(256);
    let mut registry = ProviderRegistry::new().with_allowed_models(
        provider_configs
            .into_iter()
            .filter_map(|(id, config)| Some((id, config.allowed_models?)))
            .collect(),
    );
    let deepseek_key = std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .filter(|value| !value.trim().is_empty());
    if let Some(key) = deepseek_key.as_deref() {
        deepseek::register_all(&mut registry, key);
    }

    if let Some(creds) = antigravity_creds {
        tracing::debug!(project = %creds.project_id, "credenciais Antigravity carregadas");
        tupi_app::app::App::register_antigravity_credentials(
            &registry,
            creds,
            Some(std::sync::Arc::clone(&store)),
        );
    }

    // O provedor local não tem credencial: entra no catálogo do `/models` e só
    // carrega pesos quando for selecionado.
    #[cfg(feature = "local-mistral")]
    registry.register(std::sync::Arc::new(
        tupi_providers::local::LocalProvider::with_base(data_dir(|key| std::env::var(key).ok())),
    ));

    tupi_app::app::App::sync_connected_providers(&registry, Some(&store));

    let config_result = config::from_env(|key| std::env::var(key).ok());
    let openrouter = tupi_providers::openrouter::PROVIDER_ID;
    if (registry.get(openrouter).is_some()
        || config_result
            .as_ref()
            .is_ok_and(|config| config.provider == openrouter))
        && let Err(error) = project_config::ProjectConfig::ensure_openrouter_allowed_models(&root)
    {
        eprintln!("Não foi possível inicializar providers.openrouter.allowed_models: {error}");
    }
    let log_filter = config_result
        .as_ref()
        .map(|config| config.log_filter.clone())
        .unwrap_or_else(|_| {
            std::env::var("TUPI_LOG")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "warn".to_string())
        });

    let saved_selection = tupi_app::app::App::load_selected_model(&store);
    #[cfg(feature = "local-mistral")]
    let saved_selection = saved_selection.map(|(provider, model)| {
        if let Some(replacement) = startup_target::saved_q8_replacement(&provider, &model)
            && registry.get(&provider).is_some()
        {
            eprintln!("Modelo local salvo {model} substituído por {replacement}.");
            if let Err(error) = store.save_setting("selected_model", replacement) {
                eprintln!("Não foi possível salvar {replacement}; será usado nesta sessão: {error}");
            }
            (provider, replacement.to_owned())
        } else {
            (provider, model)
        }
    });
    let connected = store.connected_providers().unwrap_or_default();
    let env_model = std::env::var("TUPI_MODEL")
        .ok()
        .or_else(|| std::env::var("DEEPSEEK_MODEL").ok())
        .filter(|value| !value.trim().is_empty());
    let target = startup_target::resolve(
        config_result,
        saved_selection,
        &registry.ids(),
        &connected,
        env_model.as_deref(),
        &registry,
    )?;
    let (provider, model) = (target.provider, target.model);
    // O LFM3 usa um ID canônico; quem decide seu quant é o runtime, na carga.
    #[cfg(feature = "local-mistral")]
    let model = if provider == tupi_providers::local::PROVIDER_ID && !model.is_empty() {
        let normalized = tupi_providers::local::normalize_local_model(&model);
        if registry.ensure_model_allowed(&provider, &normalized).is_ok() {
            normalized
        } else {
            String::new()
        }
    } else {
        model
    };

    let _log_guard = init_tracing(&log_filter);

    let run_started_at = std::time::Instant::now();

    if let Some(path) = dotenv_path {
        tracing::debug!(path = %path.display(), "arquivo .env carregado");
    }

    let root_label = root.display().to_string();
    tracing::debug!(
        name = %project.name,
        models = project.models.len(),
        path = %project_config::project_path(&root).display(),
        "configuração do projeto"
    );
    let docs_folders = project.docs_folders(&root);
    tracing::debug!(
        count = docs_folders.len(),
        folders = %docs_folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
        "pastas de documentação do projeto"
    );
    let space_enabled = config::LOCAL_MODELS
        && project.space_enabled()
        && std::env::var("TUPI_SPACE").ok().as_deref() != Some("off");
    let tokens = token::load_token(&root);
    tracing::debug!(
        max_tokens = tokens.max_tokens,
        path = %token::token_path(&root).display(),
        "teto de tokens por resposta do modelo"
    );
    let repo_thinking = thinking::load_thinking(&root);
    tracing::debug!(
        effort = %repo_thinking.effort,
        path = %thinking::thinking_path(&root).display(),
        "esforço de raciocínio padrão do repositório"
    );
    // A escolha gravada na sessão vence o padrão do arquivo.
    let session_thinking = store
        .setting(tupi_app::thinking::THINKING_KEY)
        .ok()
        .flatten()
        .is_some();
    let tool_limits = tool_config::load_tools(&root);
    tracing::debug!(
        max_tool_steps = tool_limits.max_tool_steps,
        path = %tool_config::tools_path(&root).display(),
        "limite de passos de tool call por turno"
    );
    let context_limits = config::load_context(&root);
    tracing::debug!(
        budget = context_limits.budget,
        target = context_limits.target,
        recent_results = context_limits.recent_results,
        path = %config::context_path(&root).display(),
        "configuração de compactação de contexto"
    );
    let context_profile = {
        let base = tupi_app::app::context::ContextLimits {
            budget: context_limits.budget,
            target: context_limits.target,
            recent_results: context_limits.recent_results,
        };
        let mut profile = tupi_app::app::context::ContextProfile::new(base);
        for (key, entry) in &project.models {
            profile = profile.with_model(key.clone(), entry.context_window);
        }
        profile
    };
    let resolved_context = context_profile.resolve(&provider, &model);
    tracing::debug!(
        provider = %provider,
        model = %model,
        budget = resolved_context.budget,
        target = resolved_context.target,
        "janela de contexto do modelo"
    );
    // Completa `ai.project.json` com a janela do modelo restaurado, se a
    // entrada ainda não existir. Nunca sobrescreve valor do usuário.
    record_model_window(&root, &provider, &model, resolved_context.budget);
    let prompt = prompt_config::load_prompt(&root);
    tracing::debug!(
        path = %prompt_config::prompt_path(&root).display(),
        "prompt do sistema"
    );
    let prefix = tupi_app::prompt::compose(&prompt.system);
    let available = tupi_tools::catalog(&root);
    tracing::debug!(count = available.len(), "workflows disponíveis");
    let workflows_section = tupi_tools::prompt_section(&available, &docs_folders, &root);
    let agents_section = agents_config::load_agents_section(&root);
    tracing::debug!(
        path = %agents_config::agents_path(&root).display(),
        loaded = agents_section.is_some(),
        "instruções do projeto (AGENTS.md)"
    );
    let prefix = compose_startup_prefix(&prefix, &workflows_section, agents_section.as_deref());
    let workflows = std::sync::Arc::new(tupi_tools::Catalog::new(root.clone()));
    let mut tools = ToolRegistry::new();
    let debug_dir = debug_dir(&root);
    let telemetry = tupi_app::telemetry::Telemetry::from_env(telemetry_default_path(&root));
    let mode_cell = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(
        tupi_kernel::AgentMode::Execution.as_u8(),
    ));
    let repo_key = tupi_tools::repo_key(&root);
    let sdd_store_for_tools: std::sync::Arc<dyn tupi_tools::sdd::SddStore> =
        std::sync::Arc::new(tupi_tools::sdd::FsSddStore::new(root.clone()));
    let agent_root = root.clone();
    let agent_tools = std::sync::Arc::new(move || {
        let mut registry = tupi_kernel::ToolRegistry::new();
        tupi_tools::register_agent(
            agent_root.clone(),
            &mut registry,
            tupi_tools::AgentToolsOptions::default(),
        );
        registry
    });
    let active_cell = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let runner = &tupi_kernel::sdd_config().runner;
    let mut tool_options = tupi_tools::ToolsOptions::default();
    tool_options.sdd_store = Some(sdd_store_for_tools.clone());
    tool_options.mode_cell = Some(std::sync::Arc::clone(&mode_cell));
    tool_options.shell_allow = tool_limits.shell_allow();
    tool_options.docs_folders = docs_folders.clone();
    tool_options.lang = Some(project.lang().as_str().to_string());
    // Vazio = feature desligada: nenhuma tool `mcp` e nenhuma latência de
    // startup. Servidor `enabled: false` também não vira spec, logo não é
    // spawnado.
    tool_options.mcp = mcp_specs(&project.mcp);
    tracing::debug!(servers = tool_options.mcp.len(), "servidores mcp do projeto");
    let should_download = config::should_download(
        config::docs_embedding_enabled(
            &docs_folders,
            std::env::var("TUPI_RAG_EMBEDDING").ok().as_deref(),
        ),
        space_enabled,
    );
    let embedder_slot = std::sync::Arc::new(tupi_kernel::embed::EmbedderSlot::empty());
    if config::local_embedding_enabled(
        space_enabled,
        &docs_folders,
        std::env::var("TUPI_RAG_EMBEDDING").ok().as_deref(),
    ) {
        let slot = std::sync::Arc::clone(&embedder_slot);
        let base = data_dir(|key| std::env::var(key).ok());
        tokio::spawn(async move {
            if !should_download {
                let path = tupi_infer::download::embedding_model_path(&base);
                if !path.exists() {
                    tracing::warn!("modelo de embeddings ausente; busca segue lexical");
                    return;
                }
                if let Some(embedder) = local_models::load_embedder(&path) {
                    slot.set(embedder);
                }
                return;
            }
            match tupi_infer::ensure_embedding_model(&base, &tupi_infer::HttpFetcher).await {
                Ok(path) => {
                    if let Some(embedder) = local_models::load_embedder(&path) {
                        slot.set(embedder);
                    }
                }
                Err(error) => tracing::warn!(%error, "download do embedder falhou"),
            }
        });
    }
    tool_options.embedder = Some(embedder_slot);
    tool_options.space =
        space_enabled.then(|| std::sync::Arc::new(tupi_tools::space::SpaceIndex::load(&root)));

    let shared_lfm3 = registry
        .get(tupi_providers::local::PROVIDER_ID)
        .map(local_models::lfm3_slot);
    let summaries_enabled = config::summaries_enabled(
        std::env::var("TUPI_RAG_SUMMARIES").ok().as_deref(),
    );
    if summaries_enabled {
        tool_options.generator = shared_lfm3.clone();
    }
    // O d1 não tem consumidor ainda: sobe em background para ficar pronto no
    // slot global, sem travar o boot nem falhar a sessão se o modelo faltar.
    #[cfg(feature = "local-mistral")]
    if config::decider_enabled(std::env::var("TUPI_D1").ok().as_deref()) {
        let base = data_dir(|key| std::env::var(key).ok());
        tokio::spawn(async move {
            match tupi_providers::decider::warm(&base, &tupi_infer::HttpFetcher).await {
                Ok(()) => tracing::info!("d1 pronto"),
                Err(error) => tracing::warn!(%error, "d1 indisponível"),
            }
        });
    }
    let docs_embedder = tool_options.embedder.clone();
    let docs_generator = tool_options.generator.clone();
    let docs_agent: Option<tupi_app::sdd_run::DocsAgentFactory> = if docs_folders.is_empty() {
        None
    } else {
        let root = root.clone();
        let folders = docs_folders.clone();
        Some(std::sync::Arc::new(move || {
            let mut registry = tupi_kernel::ToolRegistry::new();
            let docs = tupi_tools::register_docs_agent(
                root.clone(),
                &mut registry,
                tupi_tools::DocsAgentOptions {
                    docs_folders: folders.clone(),
                    embedder: docs_embedder.clone(),
                    generator: docs_generator.clone(),
                },
            );
            (registry, docs)
        }) as tupi_app::sdd_run::DocsAgentFactory)
    };
    // A referência fraca não cria ciclo entre App, tools e executor SDD.
    let sdd_app = Arc::new(OnceLock::new());
    if runner.auto_execute {
        let executor = AgentExecutor {
            store: sdd_store_for_tools.clone(),
            app: Arc::clone(&sdd_app),
            root: root.clone(),
            events: events.clone(),
            agent_tools,
            docs_agent: docs_agent.clone(),
            max_parallel: runner.max_parallel,
            agent_max_steps: runner.agent_max_steps,
            max_tokens: tokens.max_tokens as usize,
            agent_timeout: std::time::Duration::from_secs(runner.agent_timeout_secs),
            agent_prefix: tupi_app::sdd::compose_agent_prefix(&prefix),
            repo_key: repo_key.clone(),
            active: active_cell.clone(),
        };
        tool_options.sdd_executor = Some(Arc::new(
            move |plan: &tupi_tools::sdd::SddPlan| executor.run(plan),
        ));
    }

    let delegates = subagents::load(
        &root,
        mode_cell.clone(),
        shared_lfm3,
        &project,
        registry.clone(),
    );
    tupi_tools::register_exposed_with(
        root.clone(),
        &mut tools,
        tool_limits.exposure(),
        tool_options,
    );
    let tools = tupi_tools::subagents::coordinator_tools(tools, delegates.clone());

    let tool_names: Vec<String> = tools.specs().iter().map(|spec| spec.name.clone()).collect();
    let workflow_names: Vec<String> = available
        .iter()
        .map(|workflow| workflow.name.clone())
        .collect();
    let prompt_chars = prefix.chars().count();
    let cwd = std::env::current_dir()
        .ok()
        .map(|path| path.display().to_string());
    let state_label = state_dir().display().to_string();
    let telemetry_path = telemetry.path().map(|path| path.display().to_string());
    let telemetry_shell_path = telemetry
        .shell_path()
        .map(|path| path.display().to_string());

    telemetry.record(tupi_app::telemetry::TelemetryEvent::RunStarted(
        tupi_app::telemetry::RunStarted {
            version: env!("CARGO_PKG_VERSION").to_string(),
            model: model.clone(),
            provider: provider.clone(),
            cwd,
            root: root_label,
            state_dir: state_label,
            telemetry_path,
            telemetry_shell_path,
            log_filter: log_filter.clone(),
            max_tokens: tokens.max_tokens as usize,
            max_tool_steps: tool_limits.max_tool_steps,
            context_budget: resolved_context.budget,
            prompt_chars,
            tool_count: tool_names.len(),
            tools: tool_names,
            workflow_count: workflow_names.len(),
            workflows: workflow_names,
            store_opened: true,
            store_path: store_path.display().to_string(),
            store_error: None,
            store_error_kind: None,
        },
    ));

    let app = App::with_tools(
        registry,
        provider.clone(),
        model.clone(),
        events.clone(),
        Some(store),
        tools,
        prefix,
    )
    .with_subagents(delegates)
    .with_telemetry(telemetry.clone())
    .with_max_tokens(tokens.max_tokens as usize)
    .with_max_tool_steps(tool_limits.max_tool_steps)
    .with_context_budget(context_limits.budget)
    .with_context_target(context_limits.target)
    .with_context_recent_results(context_limits.recent_results)
    .with_context_profile(context_profile)
    .with_model_recorder({
        let root = root.clone();
        let base_budget = context_limits.budget;
        std::sync::Arc::new(move |provider: &str, model: &str| {
            record_model_window(&root, provider, model, base_budget);
        })
    })
    .with_openrouter_config_initializer({
        let root = root.clone();
        std::sync::Arc::new(move || {
            project_config::ProjectConfig::ensure_openrouter_allowed_models(&root)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    })
    .with_debug_dir(debug_dir);
    let app = if session_thinking {
        app
    } else {
        app.with_thinking(repo_thinking.effort)
    };
    let app = app
        .with_repo_key(repo_key)
        .with_mode_cell(mode_cell)
        .with_active_cell(active_cell)
        .with_sdd_store(sdd_store_for_tools.clone());
    let app = app.with_session_archive(std::sync::Arc::new(
        tupi_app::sessions::FsSessionArchive::new(root.clone()),
    ));
    let app = app.with_workflows(workflows);
    let app = app.with_memory(root.clone());
    let _ = sdd_app.set(Arc::downgrade(&app));

    let web_port = resolve_web_port(cli.web_port, project.dashboard_web_port);
    let dashboard = std::sync::Arc::new(DashboardController {
        ctx: std::sync::Arc::new(tupi_web::DashboardContext {
            root: root.clone(),
            state_dir: state_dir(),
            graph: tupi_tools::graph::GraphCache::shared(&root),
            events: events.clone(),
            queries: QueryBus::new(app.clone()),
            telemetry: telemetry.clone(),
            model: model.clone(),
            provider: provider.clone(),
        }),
        port: web_port,
        handle: tokio::sync::Mutex::new(None),
    });

    let buses = BusSet {
        commands: CommandBus::new(app.clone()),
        queries: QueryBus::new(app.clone()),
        events,
    };

    if cli.web
        && let Err(error) = tupi_tui::run::DashboardLauncher::open(dashboard.as_ref()).await
    {
        tracing::warn!(%error, "falha ao subir o dashboard");
    }

    let launcher: std::sync::Arc<dyn tupi_tui::run::DashboardLauncher> = dashboard.clone();
    let outcome = tupi_tui::run::run_with_dashboard(buses, model, provider, Some(launcher)).await;
    dashboard.shutdown().await;
    let reason = if outcome.is_ok() { "quit" } else { "error" };
    let error = outcome.as_ref().err().map(|error| error.to_string());
    telemetry.record(telemetry.run_finished(run_started_at, reason, error));
    outcome?;
    Ok(())
}

/// Mapa `mcp` do `ai.project.json` -> vocabulário neutro de `tupi-tools`.
///
/// A conversão mora aqui porque `tupi-tools` não conhece `ProjectConfig`: a
/// dependência só aponta para baixo. A ordem do `BTreeMap` mantém estável a
/// saída de `mcp(action="servers")`.
fn mcp_specs(
    servers: &std::collections::BTreeMap<String, project_config::McpServerConfig>,
) -> Vec<tupi_tools::mcp::ServerSpec> {
    servers
        .iter()
        .filter(|(_, server)| server.enabled())
        .filter_map(|(name, server)| match server {
            project_config::McpServerConfig::Local {
                command,
                env,
                read_only,
                ..
            } => Some(tupi_tools::mcp::ServerSpec {
                name: name.clone(),
                command: command.clone(),
                env: env.clone(),
                read_only: *read_only,
            }),
            // `remote` já é recusado na carga da config; se chegar até aqui,
            // fica fora do stdio em vez de virar processo inválido.
            project_config::McpServerConfig::Remote { .. } => None,
        })
        .collect()
}

fn tool_root() -> anyhow::Result<PathBuf> {
    let root = std::env::current_dir().context("não foi possível obter o diretório atual")?;
    root.canonicalize()
        .context("não foi possível resolver o diretório atual")
}

fn init_tracing(filter: &str) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let env_filter = tracing_subscriber::EnvFilter::try_new(filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));

    let directory = state_dir();
    let _ = std::fs::create_dir_all(&directory);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("tupi.log"));

    match file {
        Ok(file) => {
            let (writer, guard) = tracing_appender::non_blocking(file);
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(writer)
                .with_ansi(false)
                .try_init();
            Some(guard)
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(std::io::sink)
                .with_ansi(false)
                .try_init();
            None
        }
    }
}

fn data_dir<F>(get_env: F) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    let home = if cfg!(windows) {
        get_env("USERPROFILE").or_else(|| get_env("HOME"))
    } else {
        get_env("HOME")
    };

    PathBuf::from(home.unwrap_or_else(|| ".".to_string())).join(".tupi")
}

fn state_dir() -> PathBuf {
    if let Ok(directory) = std::env::var("XDG_STATE_HOME") {
        return PathBuf::from(directory).join("tupi");
    }

    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("tupi")
}

fn debug_dir(root: &std::path::Path) -> PathBuf {
    tupi_domain::memory::dir(root).join("debug")
}

fn telemetry_default_path(root: &std::path::Path) -> PathBuf {
    debug_dir(root).join("telemetry.jsonl")
}

fn compose_startup_prefix(
    system_prompt: &str,
    workflows_section: &str,
    agents_section: Option<&str>,
) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !system_prompt.is_empty() {
        parts.push(system_prompt);
    }
    if !workflows_section.is_empty() {
        parts.push(workflows_section);
    }
    if let Some(section) = agents_section.filter(|section| !section.is_empty()) {
        parts.push(section);
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_root_is_absolute_and_exists() {
        let root = tool_root().expect("root");
        assert!(root.is_absolute());
        assert!(root.exists());
    }

    #[test]
    fn data_dir_uses_home() {
        let dir = data_dir(|key| (key == "HOME").then(|| "/home/ana".to_string()));

        assert_eq!(dir, PathBuf::from("/home/ana/.tupi"));
    }

    #[test]
    fn data_dir_falls_back_to_current_dir() {
        assert_eq!(data_dir(|_| None), PathBuf::from("./.tupi"));
    }

    #[cfg(windows)]
    #[test]
    fn data_dir_prefers_userprofile_on_windows() {
        let dir = data_dir(|key| match key {
            "USERPROFILE" => Some("C:\\Users\\ana".to_string()),
            _ => Some("/home/ana".to_string()),
        });

        assert_eq!(dir, PathBuf::from("C:\\Users\\ana\\.tupi"));
    }

    /// Piso de prefixo do passo (T1.3): o mesmo caminho de `main` compõe o
    /// prefixo e mede cada pedaço com o estimador do planejador
    /// (`tupi_domain::tokens::estimate_message`, igual a
    /// `crates/tupi-app/src/app.rs:1156-1163`). Só mede, não mexe em orçamento.
    ///
    /// `cargo test -p tupi --bins prefix_floor -- --nocapture`
    #[test]
    fn prefix_floor_components() {
        let root = tool_root().expect("root");
        let project = startup::load_project_with_docs(&root);
        let docs_folders = project.docs_folders(&root);
        let system = tupi_app::prompt::compose(&prompt_config::load_prompt(&root).system);
        let available = tupi_tools::catalog(&root);
        let workflows_section = tupi_tools::prompt_section(&available, &docs_folders, &root);
        let agents_section = agents_config::load_agents_section(&root);
        let prefix = compose_startup_prefix(&system, &workflows_section, agents_section.as_deref());

        let tokens = |text: &str| {
            if text.is_empty() {
                0
            } else {
                tupi_domain::tokens::estimate_message(&tupi_domain::Message::new(
                    tupi_domain::Role::System,
                    text.to_string(),
                ))
            }
        };
        let (system_tokens, workflow_tokens, agents_tokens, prefix_tokens) = (
            tokens(&system),
            tokens(&workflows_section),
            tokens(agents_section.as_deref().unwrap_or_default()),
            tokens(&prefix),
        );
        let report = format!(
            "sistema {system_tokens} · workflows {workflow_tokens} · agents {agents_tokens} · composto {prefix_tokens} · workflows {} · chars sistema/agents {}/{}\n",
            available.len(),
            system.chars().count(),
            agents_section.as_deref().unwrap_or_default().chars().count()
        );
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/prefix-floor.txt");
        let _ = std::fs::write(&out, &report);
        eprintln!("prefixo: {report}");
        assert_eq!(
            prefix_tokens > 0,
            !prefix.is_empty(),
            "prefixo vazio não paga cota; prefixo não vazio precisa aparecer na conta"
        );
    }

    #[test]
    fn telemetry_defaults_to_repo_debug_dir() {
        let path = telemetry_default_path(std::path::Path::new("/repo"));
        assert_eq!(
            path,
            PathBuf::from("/repo/.agents/tupi/debug/telemetry.jsonl")
        );
    }

    #[test]
    fn compose_startup_prefix_includes_agents_after_workflows() {
        let out = compose_startup_prefix(
            "BASE",
            "## Workflows\n\nDisponíveis: feature.",
            Some("## Instruções do projeto (AGENTS.md)\n\nRegras."),
        );
        assert_eq!(
            out,
            "BASE\n\n## Workflows\n\nDisponíveis: feature.\n\n## Instruções do projeto (AGENTS.md)\n\nRegras."
        );
    }

    #[test]
    fn compose_startup_prefix_skips_empty_sections() {
        assert_eq!(compose_startup_prefix("BASE", "", None), "BASE");
        assert_eq!(
            compose_startup_prefix(
                "BASE",
                "",
                Some("## Instruções do projeto (AGENTS.md)\n\nRegras.")
            ),
            "BASE\n\n## Instruções do projeto (AGENTS.md)\n\nRegras."
        );
    }

    /// Ausente ou `enabled: false` não vira spec: sem spec não há tool `mcp`
    /// nem processo spawnado no startup.
    #[test]
    fn mcp_specs_skips_absent_and_disabled_servers() {
        let path = std::path::Path::new("ai.project.json");

        let absent = project_config::parse_project(r#"{"name":"p"}"#, path).expect("config válida");
        assert!(mcp_specs(&absent.mcp).is_empty());

        let disabled = project_config::parse_project(
            r#"{"name":"p","mcp":{"git":{"type":"local","command":["mcp-git"],"enabled":false}}}"#,
            path,
        )
        .expect("config válida");
        assert!(mcp_specs(&disabled.mcp).is_empty());
    }

    /// Servidor ligado atravessa a fronteira como spec neutro, com `env` e
    /// `read_only` preservados.
    #[test]
    fn mcp_specs_carry_an_enabled_local_server() {
        let config = project_config::parse_project(
            r#"{"name":"p","mcp":{"filesystem":{"type":"local","command":["mcp-fs","."],"read_only":true,"env":{"TOKEN":"s3cr3t"}}}}"#,
            std::path::Path::new("ai.project.json"),
        )
        .expect("config válida");

        let specs = mcp_specs(&config.mcp);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "filesystem");
        assert_eq!(specs[0].command, vec!["mcp-fs".to_string(), ".".to_string()]);
        assert!(specs[0].read_only);
        assert_eq!(specs[0].env.get("TOKEN").map(String::as_str), Some("s3cr3t"));
    }
}
mod token;
mod thinking;

/// Opções de linha de comando do binário.
#[derive(Debug, Default, PartialEq, Eq)]
struct CliOptions {
    web: bool,
    web_port: u16,
}

fn setting_usize(store: &tupi_store::Store, key: &str, default: usize) -> usize {
    store
        .setting(key)
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

/// Orçamento de passos dos agentes SDD: `sdd.agent_max_steps` vence; sem ele,
/// vale o mesmo limite de passos do turno principal (`configs/tools.ron`).
fn sdd_agent_steps(store: &tupi_store::Store, turn_steps: usize) -> usize {
    setting_usize(store, "sdd.agent_max_steps", turn_steps)
}

/// Grava `models[provider/modelo].context_window` em `ai.project.json`.
///
/// Escrita best-effort: erro de I/O ou JSON inválido vira aviso no log e nunca
/// derruba o boot nem a troca de modelo. Chave vazia não cria entrada.
fn record_model_window(root: &std::path::Path, provider: &str, model: &str, context_window: usize) {
    let Some(key) = project_config::ProjectConfig::model_key(provider, model) else {
        return;
    };
    match project_config::ProjectConfig::record_model_window(root, &key, context_window) {
        Ok(true) => tracing::debug!(key = %key, context_window, "janela do modelo gravada"),
        Ok(false) => {}
        Err(error) => tracing::warn!(
            %error,
            key = %key,
            "não foi possível gravar a janela do modelo"
        ),
    }
}

/// Argumentos de `tupi install`, quando o subcomando é o primeiro argumento.
///
/// O despacho por este caminho precede `dotenvy`, a abertura do redb e a
/// leitura da chave de API, então `tupi install` roda sem `TUPI_CLI_*`.
fn install_args(args: &[String]) -> Option<&[String]> {
    match args.get(1).map(String::as_str) {
        Some("install") => Some(&args[2..]),
        _ => None,
    }
}

#[cfg(test)]
mod install_args_tests {
    use super::install_args;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn the_subcommand_is_recognised_without_any_control_flag() {
        let cli = args(&["tupi", "install"]);
        assert_eq!(install_args(&cli).map(<[String]>::len), Some(0));
    }

    #[test]
    fn every_control_flag_follows_the_subcommand() {
        let cli = args(&["tupi", "install", "--print", "--shell", "fish"]);
        let tail: &[String] = &cli[2..];
        assert_eq!(install_args(&cli), Some(tail));
    }

    #[test]
    fn the_tui_path_without_the_subcommand_is_left_alone() {
        assert_eq!(install_args(&args(&["tupi"])), None);
        assert_eq!(install_args(&[]), None);
        assert_eq!(
            install_args(&args(&["tupi", "--web", "--web-port", "7788"])),
            None
        );
        assert_eq!(install_args(&args(&["tupi", "--web", "install"])), None);
    }
}

fn parse_cli_options(args: &[String]) -> anyhow::Result<CliOptions> {
    let mut options = CliOptions::default();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--web" => options.web = true,
            "--web-port" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("--web-port exige um número de porta"))?;
                options.web_port = value.parse::<u16>().map_err(|error| {
                    anyhow::anyhow!("porta inválida para --web-port: {value} ({error})")
                })?;
            }
            _ => {}
        }
        index += 1;
    }
    Ok(options)
}

/// Mantém o servidor do dashboard vivo durante a sessão e o reabre sob demanda.
/// Porta efetiva do dashboard: a flag explícita vence; senão, o projeto define.
fn resolve_web_port(cli_port: u16, project_port: Option<u16>) -> u16 {
    if cli_port > 0 {
        cli_port
    } else {
        project_port.unwrap_or(0)
    }
}

struct DashboardController {
    ctx: std::sync::Arc<tupi_web::DashboardContext>,
    port: u16,
    handle: tokio::sync::Mutex<Option<tupi_web::DashboardHandle>>,
}

impl DashboardController {
    async fn open(&self) -> Result<String, String> {
        let mut handle = self.handle.lock().await;
        if handle.is_none() {
            let started = tupi_web::start_server(std::sync::Arc::clone(&self.ctx), self.port)
                .await
                .map_err(|error| error.to_string())?;
            tupi_web::browser::open_browser(started.url());
            *handle = Some(started);
        }
        Ok(handle
            .as_ref()
            .map(|handle| handle.url().to_string())
            .unwrap_or_default())
    }

    async fn shutdown(&self) {
        if let Some(handle) = self.handle.lock().await.take() {
            handle.shutdown().await;
        }
    }
}

#[async_trait::async_trait]
impl tupi_tui::run::DashboardLauncher for DashboardController {
    async fn open(&self) -> Result<String, String> {
        DashboardController::open(self).await
    }
}

#[cfg(test)]
mod cli_tests {
    use super::parse_cli_options;

    #[test]
    fn parse_cli_options_handles_web_flags_and_rejects_invalid_port() {
        let default = parse_cli_options(&["tupi".to_string()]).unwrap();
        assert!(!default.web);
        assert_eq!(default.web_port, 0);

        let enabled = parse_cli_options(&[
            "tupi".to_string(),
            "--web".to_string(),
            "--web-port".to_string(),
            "7788".to_string(),
        ])
        .unwrap();
        assert!(enabled.web);
        assert_eq!(enabled.web_port, 7788);

        assert!(
            parse_cli_options(&[
                "tupi".to_string(),
                "--web-port".to_string(),
                "abc".to_string()
            ])
            .is_err()
        );
        assert!(parse_cli_options(&["tupi".to_string(), "--web-port".to_string()]).is_err());
    }
}

#[cfg(test)]
mod model_window_tests {
    use super::record_model_window;
    use crate::project_config;

    #[test]
    fn the_boot_records_the_window_of_the_model_in_use() {
        let dir = tempfile::tempdir().unwrap();
        record_model_window(dir.path(), "prov_b", "model_2", 64_000);

        let config = project_config::read_project(dir.path()).unwrap();
        assert_eq!(config.models["prov_b/model_2"].context_window, Some(64_000));
    }

    #[test]
    fn an_existing_window_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            project_config::project_path(dir.path()),
            r#"{"name":"x","models":{"prov_b/model_2":{"context_window":1024}}}"#,
        )
        .unwrap();

        record_model_window(dir.path(), "prov_b", "model_2", 64_000);

        let config = project_config::read_project(dir.path()).unwrap();
        assert_eq!(config.models["prov_b/model_2"].context_window, Some(1024));
    }

    #[test]
    fn an_unwritable_file_does_not_break_the_call() {
        let dir = tempfile::tempdir().unwrap();
        // `ai.project.json` como diretório força erro de I/O mesmo rodando
        // como root, onde permissões de arquivo não restringem nada.
        std::fs::create_dir(project_config::project_path(dir.path())).unwrap();

        record_model_window(dir.path(), "prov_b", "model_2", 64_000);

        assert!(matches!(
            project_config::read_project(dir.path()),
            Err(project_config::ProjectConfigError::Read { .. })
        ));
    }

    #[test]
    fn an_empty_provider_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        record_model_window(dir.path(), "", "model_2", 64_000);
        assert!(!project_config::project_path(dir.path()).exists());
    }
}

#[cfg(test)]
mod web_port_tests {
    use super::resolve_web_port;

    #[test]
    fn cli_port_wins_over_the_project_configuration() {
        assert_eq!(resolve_web_port(7788, Some(9000)), 7788);
    }

    #[test]
    fn the_project_port_applies_when_the_flag_is_absent() {
        assert_eq!(resolve_web_port(0, Some(9000)), 9000);
    }

    #[test]
    fn without_any_port_the_os_picks_one() {
        assert_eq!(resolve_web_port(0, None), 0);
    }
}
