use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;

use tupi_kernel::ProviderRegistry;
use tupi_kernel::generate::GeneratorSlot;
use tupi_tools::subagents::{Agent, AgentBackend, AgentConfig, DelegateTool};

use crate::project_config::ProjectConfig;

#[test]
fn select_model_respects_explicit_override() {
    let legacy = "/models/custom.gguf";
    assert!(matches!(select_model(Ok(Some("local/lfm3")), legacy), ModelSelection::Lfm3));
    assert!(matches!(
        select_model(Ok(Some("local/lfm3-q8")), legacy),
        ModelSelection::Remote { provider, model } if provider == "local" && model == "lfm3-q8"
    ));
    assert!(matches!(select_model(Ok(None), "lfm3"), ModelSelection::Lfm3));
    assert!(matches!(select_model(Ok(None), legacy), ModelSelection::Invalid(_)));
    assert!(matches!(
        select_model(Ok(Some("openrouter/anthropic/modelo")), legacy),
        ModelSelection::Remote { provider, model } if provider == "openrouter" && model == "anthropic/modelo"
    ));
    for invalid in [
        Ok(Some("")),
        Ok(Some("lfm3")),
        Ok(Some("openrouter/")),
        Ok(Some("/lfm3")),
        Err("modelo precisa ser texto".into()),
    ] {
        assert!(matches!(select_model(invalid, legacy), ModelSelection::Invalid(_)));
    }
}

enum ModelSelection {
    Lfm3,
    Remote { provider: String, model: String },
    Invalid(String),
}

fn select_model(configured: Result<Option<&str>, String>, legacy: &str) -> ModelSelection {
    let raw = match configured {
        Ok(Some(raw)) => raw,
        Ok(None) if legacy == "lfm3" => return ModelSelection::Lfm3,
        Ok(None) => return ModelSelection::Invalid(
            "carga por caminho GGUF desativada; configure local/lfm3 ou um provedor/modelo".into(),
        ),
        Err(err) => return ModelSelection::Invalid(err),
    };
    match raw.split_once('/') {
        Some(("local", "lfm3")) => ModelSelection::Lfm3,
        Some((provider, model))
            if !provider.is_empty() && !model.is_empty() && !raw.chars().any(char::is_whitespace) =>
        {
            ModelSelection::Remote { provider: provider.into(), model: model.into() }
        }
        _ => ModelSelection::Invalid("use o formato provedor/modelo (ex.: local/lfm3)".into()),
    }
}

pub fn load(
    root: &Path,
    mode: Arc<AtomicU8>,
    shared_lfm3: Option<Arc<GeneratorSlot>>,
    project: &ProjectConfig,
    registry: ProviderRegistry,
) -> Arc<DelegateTool> {
    let entry = |agent: Agent| {
        let cfg = AgentConfig::load(root, agent);
        let backend = match select_model(project.agent_model(agent.name()), &cfg.model) {
            ModelSelection::Lfm3 => match &shared_lfm3 {
                Some(slot) => AgentBackend::Local(Arc::clone(slot)),
                None => AgentBackend::Unavailable(format!(
                    "LFM3 de {} indisponível: binário sem local-mistral", agent.name()
                )),
            },
            ModelSelection::Remote { provider, model } => AgentBackend::Remote {
                registry: registry.clone(),
                provider,
                model,
                runtime: tokio::runtime::Handle::current(),
            },
            ModelSelection::Invalid(error) => {
                AgentBackend::Unavailable(format!("modelo de {} inválido: {error}", agent.name()))
            }
        };
        (cfg, backend)
    };
    let explore = entry(Agent::Explore);
    let writer = entry(Agent::Writer);
    Arc::new(DelegateTool::with_backends(root.to_path_buf(), mode, explore, writer))
}
