//! Padrão do repositório para o esforço de raciocínio (`configs/thinking.ron`).
//!
//! Mesmo contrato de [`crate::token`]: o arquivo é opcional, ausência ou erro
//! caem em `auto` e geram aviso no log. A escolha da sessão gravada em redb
//! continua vencendo este padrão; ele só vale quando não há nada gravado.

use std::path::{Path, PathBuf};

use tupi_domain::ThinkingMode;

use crate::token::{CONFIG_DIR, FileConfigError};

/// Nome do arquivo dentro de `configs/`.
const FILE_NAME: &str = "thinking.ron";

/// Conteúdo de `configs/thinking.ron`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThinkingConfig {
    /// Nível de esforço padrão do repositório na escada
    /// `auto|off|low|medium|high|xhigh`.
    pub effort: ThinkingMode,
}

impl Default for ThinkingConfig {
    fn default() -> Self {
        Self {
            effort: ThinkingMode::Auto,
        }
    }
}

/// Caminho de `configs/thinking.ron` sob `root`.
pub fn thinking_path(root: &Path) -> PathBuf {
    root.join(CONFIG_DIR).join(FILE_NAME)
}

/// Interpreta o texto de `configs/thinking.ron`.
///
/// Campo desconhecido e rótulo fora da escada são recusados pelo próprio
/// `serde`: `deny_unknown_fields` barra o campo e o `Deserialize` de
/// [`ThinkingMode`] barra o valor, listando os aceitos na mensagem.
pub fn parse_thinking(text: &str, path: &Path) -> Result<ThinkingConfig, FileConfigError> {
    ron::from_str(text).map_err(|source| FileConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

/// Lê e interpreta `configs/thinking.ron` sob `root`.
pub fn read_thinking(root: &Path) -> Result<ThinkingConfig, FileConfigError> {
    let path = thinking_path(root);
    let text = std::fs::read_to_string(&path).map_err(|source| FileConfigError::Read {
        path: path.clone(),
        source,
    })?;
    parse_thinking(&text, &path)
}

/// Lê o esforço padrão do repositório; ausência ou erro caem em `auto`.
pub fn load_thinking(root: &Path) -> ThinkingConfig {
    match read_thinking(root) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "configuração de esforço indisponível; usando o padrão");
            ThinkingConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn the_checked_in_file_is_valid() {
        let config = read_thinking(&repo_root())
            .expect("configs/thinking.ron precisa existir e ser válido");
        assert_eq!(config.effort, ThinkingMode::Auto);
    }

    #[test]
    fn omitted_field_uses_the_default() {
        let path = Path::new("thinking.ron");
        let config = parse_thinking("()", path).unwrap();
        assert_eq!(config.effort, ThinkingMode::Auto);
    }

    #[test]
    fn explicit_effort_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(CONFIG_DIR)).unwrap();
        std::fs::write(thinking_path(dir.path()), "(effort: \"xhigh\")").unwrap();
        let config = read_thinking(dir.path()).unwrap();
        assert_eq!(config.effort, ThinkingMode::XHigh);
    }

    #[test]
    fn an_unknown_value_is_refused() {
        let path = Path::new("configs/thinking.ron");
        let error = parse_thinking("(effort: \"turbo\")", path).unwrap_err();
        assert!(error.to_string().contains("configs/thinking.ron"), "{error}");
        assert!(error.to_string().contains("auto|off|low|medium|high|xhigh"), "{error}");
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let path = Path::new("thinking.ron");
        assert!(parse_thinking("(effort: \"high\", esforco: \"low\")", path).is_err());
    }

    #[test]
    fn a_broken_file_names_its_path() {
        let path = Path::new("configs/thinking.ron");
        let error = parse_thinking("(effort: ", path).unwrap_err();
        assert!(error.to_string().contains("configs/thinking.ron"), "{error}");
    }

    #[test]
    fn a_missing_file_falls_back_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_thinking(dir.path()).effort, ThinkingMode::Auto);
    }
}
