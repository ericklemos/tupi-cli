use crate::config::{Config, ConfigError};
use tupi_kernel::ProviderRegistry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub provider: String,
    pub model: String,
}

/// Compatibilidade apenas para escolhas persistidas por versões antigas.
#[cfg(any(feature = "local-mistral", test))]
pub(crate) fn saved_q8_replacement(provider: &str, model: &str) -> Option<&'static str> {
    if provider != tupi_providers::local::PROVIDER_ID {
        return None;
    }
    match model {
        "lfm3-bf16" | "lfm3-q8" | "lfm3-q6" | "lfm3-q5" | "lfm3-q4" => Some("lfm3"),
        "lfm2.5-bf16" => Some("lfm2.5-q8"),
        "lfm2.5-mini-bf16" => Some("lfm2.5-mini-q8"),
        _ => None,
    }
}

/// Resolve o destino efetivo do boot: seleção salva permitida, alvo do ambiente
/// ou o único provedor conectado. Um alvo restrito pode abrir sem modelo.
pub(crate) fn resolve(
    config: Result<Config, ConfigError>,
    saved: Option<(String, String)>,
    registered: &[String],
    connected: &[String],
    env_model: Option<&str>,
    policy: &ProviderRegistry,
) -> Result<Target, ConfigError> {
    let saved = saved.filter(|(provider, _)| registered.contains(provider));
    if let Some((provider, model)) = &saved
        && policy.ensure_model_allowed(provider, model).is_ok()
    {
        return Ok(Target {
            provider: provider.clone(),
            model: model.clone(),
        });
    }

    let target = |provider: String, mut model: String| {
        if policy.ensure_model_allowed(&provider, &model).is_err() {
            model.clear();
        }
        Target { provider, model }
    };

    match config {
        Ok(config) => Ok(target(config.provider, config.model)),
        Err(error) => {
            let openrouter = tupi_providers::openrouter::PROVIDER_ID;
            let mut eligible = connected
                .iter()
                .filter(|id| registered.iter().any(|registered| registered == *id));
            let (Some(provider), None) = (eligible.next(), eligible.next()) else {
                return saved
                    .map(|(provider, _)| target(provider, String::new()))
                    .or_else(|| {
                        (registered.iter().any(|id| id == openrouter)
                            && connected.iter().any(|id| id == openrouter))
                        .then(|| target(openrouter.to_owned(), String::new()))
                    })
                    .ok_or(error);
            };
            let provider = provider.clone();
            let model = env_model
                .map(str::to_string)
                .or_else(|| crate::config::default_model(&provider).map(str::to_string));

            match model {
                Some(model) => Ok(target(provider, model)),
                None if provider == openrouter => Ok(target(provider, String::new())),
                None => Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(provider: &str, model: &str) -> Config {
        Config {
            api_key: "sk-test".to_string(),
            model: model.to_string(),
            log_filter: "info".to_string(),
            provider: provider.to_string(),
        }
    }

    fn missing_key() -> ConfigError {
        ConfigError::Missing("DEEPSEEK_API_KEY")
    }

    fn target(provider: &str, model: &str) -> Target {
        Target {
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    #[test]
    fn saved_bf16_replacements_keep_the_family() {
        for (old, new) in [
            ("lfm3-bf16", "lfm3"),
            ("lfm3-q8", "lfm3"),
            ("lfm3-q4", "lfm3"),
            ("lfm2.5-bf16", "lfm2.5-q8"),
            ("lfm2.5-mini-bf16", "lfm2.5-mini-q8"),
        ] {
            assert_eq!(saved_q8_replacement("local", old), Some(new));
            assert_eq!(saved_q8_replacement("deepseek", old), None);
            assert_eq!(saved_q8_replacement("local", new), None);
        }
    }

    #[test]
    fn saved_registered_provider_wins() {
        let resolved = resolve(
            Ok(config("deepseek", "deepseek-flash")),
            Some(("openrouter".to_string(), "openrouter/auto".to_string())),
            &["openrouter".to_string()],
            &[],
            None,
            &ProviderRegistry::new().with_allowed_models(
                [("openrouter".into(), vec!["openrouter/auto".into()])].into(),
            ),
        )
        .unwrap();

        assert_eq!(resolved, target("openrouter", "openrouter/auto"));
    }

    #[test]
    fn env_config_is_used_without_saved_selection() {
        let resolved = resolve(
            Ok(config("deepseek", "deepseek-flash")),
            None,
            &["deepseek".to_string()],
            &[],
            None,
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("deepseek", "deepseek-flash"));
    }

    #[test]
    fn single_connected_provider_is_the_fallback() {
        let resolved = resolve(
            Err(missing_key()),
            None,
            &["openrouter".to_string()],
            &["openrouter".to_string()],
            None,
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("openrouter", ""));
    }

    #[test]
    fn two_connected_providers_without_saved_selection_keep_the_config_error() {
        let error = resolve(
            Err(missing_key()),
            None,
            &["openai-plan".into(), "antigravity".into()],
            &["openai-plan".into(), "antigravity".into()],
            None,
            &ProviderRegistry::new(),
        )
        .unwrap_err();

        assert!(error.to_string().contains("DEEPSEEK_API_KEY"));
    }

    #[test]
    fn connected_openrouter_can_boot_without_a_model_alongside_other_providers() {
        let connected = ["openrouter".into(), "antigravity".into()];
        let resolved = resolve(
            Err(missing_key()),
            None,
            &connected,
            &connected,
            None,
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("openrouter", ""));
    }

    #[test]
    fn connected_provider_missing_from_registry_is_ignored() {
        let resolved = resolve(
            Err(missing_key()),
            None,
            &["openrouter".to_string()],
            &["openrouter".to_string(), "antigravity".to_string()],
            None,
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("openrouter", ""));
    }

    #[test]
    fn fallback_uses_env_model_before_the_default() {
        let resolved = resolve(
            Err(missing_key()),
            None,
            &["openrouter".to_string()],
            &["openrouter".to_string()],
            Some("anthropic/claude-3.5-sonnet"),
            &ProviderRegistry::new().with_allowed_models(
                [(
                    "openrouter".into(),
                    vec!["anthropic/claude-3.5-sonnet".into()],
                )]
                .into(),
            ),
        )
        .unwrap();

        assert_eq!(
            resolved,
            target("openrouter", "anthropic/claude-3.5-sonnet")
        );
    }

    #[test]
    fn blocked_saved_model_does_not_override_an_allowed_target() {
        let resolved = resolve(
            Ok(config("deepseek", "deepseek-flash")),
            Some(("openrouter".into(), "openrouter/auto".into())),
            &["openrouter".into(), "deepseek".into()],
            &["openrouter".into()],
            None,
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("deepseek", "deepseek-flash"));
    }

    #[test]
    fn blocked_environment_model_opens_without_a_model() {
        let resolved = resolve(
            Ok(config("openrouter", "openrouter/auto")),
            None,
            &[],
            &[],
            Some("openrouter/auto"),
            &ProviderRegistry::new(),
        )
        .unwrap();

        assert_eq!(resolved, target("openrouter", ""));
    }
}
