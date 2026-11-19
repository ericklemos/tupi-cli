//! Limite de tool calls por turno em `configs/tools.ron`.
//!
//! O arquivo é opcional: ausência ou erro caem no padrão e geram aviso
//! no log, para que o Tupi nunca deixe de subir por causa de config.

use std::path::{Path, PathBuf};

use crate::token::{CONFIG_DIR, FileConfigError};

/// Limite de passos de tool call usado quando `configs/tools.ron` está ausente.
pub const DEFAULT_MAX_TOOL_STEPS: usize = 30;

/// Seção `shell`: quais binários a tool `shell` aceita rodar.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellConfig {
    /// Binários liberados, por basename. Vazio é ausência: vale o projeto.
    pub allow: Vec<String>,
}

/// Conteúdo de `configs/tools.ron`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolConfig {
    /// Quantos passos com tool calls o modelo pode dar por turno.
    pub max_tool_steps: usize,
    /// Nomes das tools expostas ao modelo. Vazio deixa só o conjunto núcleo.
    #[serde(default)]
    pub expose: Vec<String>,
    /// Expõe todas as tools registradas, ignorando `expose`.
    #[serde(default)]
    pub expose_all: bool,
    /// Allowlist da tool `shell`. Ausente deixa `ai.project.json` mandar.
    #[serde(default)]
    pub shell: Option<ShellConfig>,
}

impl ToolConfig {
    /// Perfil de exposição de tools derivado desta configuração.
    pub fn exposure(&self) -> tupi_tools::Exposure<'_> {
        if self.expose_all {
            tupi_tools::Exposure::All
        } else if self.expose.is_empty() {
            tupi_tools::Exposure::Core
        } else {
            tupi_tools::Exposure::Only(&self.expose)
        }
    }

    /// Allowlist do `shell` declarada aqui, pronta para o `ShellTool`.
    ///
    /// `None` mantém o caminho antigo (`ai.project.json` e, sem ele, o padrão
    /// do código): lista vazia é ausência, como em `expose`.
    pub fn shell_allow(&self) -> Option<Vec<String>> {
        let shell = self.shell.as_ref()?;
        if shell.allow.is_empty() {
            return None;
        }
        Some(shell.allow.clone())
    }
}

impl Default for ToolConfig {
    fn default() -> Self {
        Self {
            max_tool_steps: DEFAULT_MAX_TOOL_STEPS,
            expose: Vec::new(),
            expose_all: false,
            shell: None,
        }
    }
}

/// Caminho de `configs/tools.ron` sob `root`.
pub fn tools_path(root: &Path) -> PathBuf {
    root.join(CONFIG_DIR).join("tools.ron")
}

/// Interpreta o texto de `configs/tools.ron`.
pub fn parse_tools(text: &str, path: &Path) -> Result<ToolConfig, FileConfigError> {
    let parsed: ToolConfig = ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|source| FileConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
    if parsed.max_tool_steps == 0 {
        return Err(FileConfigError::ZeroToolSteps);
    }
    Ok(parsed)
}

/// Lê e interpreta `configs/tools.ron` sob `root`.
pub fn read_tools(root: &Path) -> Result<ToolConfig, FileConfigError> {
    let path = tools_path(root);
    let text = std::fs::read_to_string(&path).map_err(|source| FileConfigError::Read {
        path: path.clone(),
        source,
    })?;
    parse_tools(&text, &path)
}

/// Lê o limite de passos; ausência ou erro caem no padrão.
pub fn load_tools(root: &Path) -> ToolConfig {
    match read_tools(root) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "configuração de tool calls indisponível; usando o padrão");
            ToolConfig::default()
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
        let config =
            read_tools(&repo_root()).expect("configs/tools.ron precisa existir e ser válido");
        assert!(config.max_tool_steps > 0);
    }

    #[test]
    fn omitted_field_uses_the_default_limit() {
        let path = Path::new("tools.ron");
        let config = parse_tools("()", path).unwrap();
        assert_eq!(config.max_tool_steps, DEFAULT_MAX_TOOL_STEPS);
    }

    #[test]
    fn explicit_limit_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(CONFIG_DIR)).unwrap();
        std::fs::write(tools_path(dir.path()), "(max_tool_steps: 12)").unwrap();
        let config = read_tools(dir.path()).unwrap();
        assert_eq!(config.max_tool_steps, 12);
    }

    #[test]
    fn zero_limit_is_refused() {
        let path = Path::new("configs/tools.ron");
        let result = parse_tools("(max_tool_steps: 0)", path);
        assert!(matches!(result, Err(FileConfigError::ZeroToolSteps)));
    }

    #[test]
    fn a_broken_file_names_its_path() {
        let path = Path::new("configs/tools.ron");
        let error = parse_tools("(max_tool_steps: ", path).unwrap_err();
        assert!(error.to_string().contains("configs/tools.ron"), "{error}");
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let path = Path::new("tools.ron");
        assert!(parse_tools("(max_tool_steps: 1, passos: 2)", path).is_err());
    }

    #[test]
    fn the_shell_section_lists_the_allowed_binaries() {
        let path = Path::new("tools.ron");
        let config = parse_tools(r#"(shell: (allow: ["jq", "git"]))"#, path).unwrap();
        assert_eq!(config.shell_allow().unwrap(), vec!["jq", "git"]);
    }

    #[test]
    fn an_empty_shell_section_leaves_the_project_in_charge() {
        let path = Path::new("tools.ron");
        let config = parse_tools("(shell: (allow: []))", path).unwrap();
        assert!(config.shell_allow().is_none());
    }

    #[test]
    fn an_unknown_shell_field_is_refused() {
        let path = Path::new("tools.ron");
        assert!(parse_tools(r#"(shell: (allows: ["jq"]))"#, path).is_err());
    }

    #[test]
    fn a_missing_file_falls_back_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_tools(dir.path()).max_tool_steps,
            DEFAULT_MAX_TOOL_STEPS
        );
    }

    #[test]
    fn default_config_registers_only_core_tools_when_wired_to_register_exposed() {
        let cfg = ToolConfig::default();
        let mut exposed = tupi_kernel::ToolRegistry::new();
        tupi_tools::register_exposed(repo_root(), &mut exposed, cfg.exposure());

        let mut all = tupi_kernel::ToolRegistry::new();
        tupi_tools::register(repo_root(), &mut all);

        assert!(exposed.specs().len() < all.specs().len());
        assert!(exposed.has("read"));
        assert!(exposed.has("edit"));
        // `edit` só cobre símbolo Rust: sem write/patch, .md/.toml/.json ficam
        // somente leitura no modo exec (o perfil default do TUI).
        assert!(exposed.has("write"));
        assert!(exposed.has("patch"));
        assert!(exposed.has("lookup"));
        assert!(exposed.has("map"));
        // Todo truncamento manda o modelo chamar a tool de recuperação; ela
        // precisa existir no conjunto núcleo para o corpo omitido ser recuperável.
        assert!(
            exposed.has("peek"),
            "peek ausente do núcleo: {:?}",
            exposed
                .specs()
                .iter()
                .map(|spec| spec.name.clone())
                .collect::<Vec<_>>()
        );
    }
}
