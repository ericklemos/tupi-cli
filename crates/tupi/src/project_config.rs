use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROJECT_FILE: &str = "ai.project.json";
const FALLBACK_NAME: &str = "project";

use std::collections::BTreeMap;

#[path = "archive_config.rs"]
pub mod archive_config;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Configuração do índice vetorial local ("space").
pub struct SpaceConfig {
    /// `false` desliga o worker e a fusão densa. Ausente = ligado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelConfig {
    /// Janela de contexto do modelo, em tokens. Ausente ou zero mantém o
    /// default de `configs/context.ron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
}

/// Valor padrão de `enabled`: servidor declarado está ligado.
fn default_true() -> bool {
    true
}

/// `enabled: true` é o default e não precisa aparecer no arquivo.
fn is_true(value: &bool) -> bool {
    *value
}

/// `read_only: false` é o default e não precisa aparecer no arquivo.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Um servidor MCP declarado em `ai.project.json`, sob a chave `mcp`.
///
/// O campo `type` escolhe o transporte: `local` fala JSON-RPC 2.0 por stdio
/// com um processo filho; `remote` fica reservado para a fase seguinte e é
/// recusado na carga.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpServerConfig {
    /// Transporte stdio: `command` é spawnado e conversa JSON-RPC 2.0.
    Local {
        /// Programa e argumentos, em ordem. O primeiro item é o executável.
        command: Vec<String>,
        /// Variáveis de ambiente extras do processo filho. Nunca vão para log
        /// nem para mensagem de erro.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        /// `false` desliga o servidor sem apagar a configuração.
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        enabled: bool,
        /// `true` declara que toda tool do servidor é leitura, o que deixa
        /// `mcp(action="call")` com efeito ReadOnly em vez de Opaque.
        #[serde(default, skip_serializing_if = "is_false")]
        read_only: bool,
    },
    /// Transporte remoto (SSE/HTTP). Ainda não suportado nesta fase.
    Remote {
        /// Endpoint do servidor.
        url: String,
        /// Cabeçalhos extras da requisição. Nunca vão para log nem para
        /// mensagem de erro.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        /// `false` desliga o servidor sem apagar a configuração.
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        enabled: bool,
    },
}

impl McpServerConfig {
    /// Servidor ligado? Ausente no arquivo = ligado.
    pub fn enabled(&self) -> bool {
        match self {
            Self::Local { enabled, .. } | Self::Remote { enabled, .. } => *enabled,
        }
    }

    /// O servidor declara que todas as suas tools são de leitura.
    pub fn read_only(&self) -> bool {
        match self {
            Self::Local { read_only, .. } => *read_only,
            Self::Remote { .. } => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Ausente preserva o comportamento padrão do provedor. `[]` bloqueia tudo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_models: Option<Vec<String>>,
}

/// Configuração do projeto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// Nome do projeto.
    pub name: String,
    /// Língua da documentação. Ausente na leitura é preenchido a partir do
    /// locale do sistema por `load_or_create`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<Lang>,
    /// Pastas com documentação do projeto, relativas ao root.
    ///
    /// Entradas vazias, absolutas ou com `..` são recusadas na carga.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs_folders: Vec<String>,
    /// Janelas de contexto por modelo. A chave é `provider/modelo`, com
    /// fallback para apenas o nome do modelo.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelConfig>,
    /// Mantém entradas inválidas para que o agente falhe sem acionar o `.ron`.
    #[serde(default, deserialize_with = "present_json", skip_serializing_if = "Option::is_none")]
    pub(crate) agents: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Porta local do dashboard web. Ausente ou zero deixa o SO escolher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboard_web_port: Option<u16>,
    /// Índice vetorial local do repositório. Ausente liga por padrão.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceConfig>,
    /// Acervo persistente do modo docs. Ausente desliga o modo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<archive_config::ArchiveConfig>,
    /// Servidores MCP por nome. Ausente desliga a feature: nenhuma tool extra
    /// e nenhuma latência de startup.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp: BTreeMap<String, McpServerConfig>,
}

fn present_json<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

pub use crate::lang::Lang;
/// Pasta de documentação padrão quando `docs_folders` está ausente ou vazio.
const DEFAULT_DOCS_FOLDER: &str = "docs";
impl ProjectConfig {
    pub fn agent_model(&self, agent: &str) -> Result<Option<&str>, String> {
        let Some(agents) = &self.agents else { return Ok(None) };
        let agents = agents.as_object().ok_or("ai.project.json: agents deve ser um objeto")?;
        let Some(entry) = agents.get(agent) else { return Ok(None) };
        let entry = entry.as_object().ok_or_else(|| {
            format!("ai.project.json: agents.{agent} deve ser um objeto")
        })?;
        entry.get("model").map(|model| {
            model.as_str().ok_or_else(|| {
                format!("ai.project.json: agents.{agent}.model deve ser texto")
            })
        }).transpose()
    }

    /// Materializa o padrão do OpenRouter sem descartar campos desconhecidos.
    #[cfg(test)]
    pub fn ensure_openrouter_allowed_models(root: &Path) -> Result<bool, ProjectConfigError> {
        let path = project_path(root);
        let mut value = editable_project(root, &path)?;
        let invalid = || ProjectConfigError::NotAnObject { path: path.clone() };
        let provider_id = tupi_providers::openrouter::PROVIDER_ID;
        let openrouter = value
            .as_object_mut()
            .ok_or_else(invalid)?
            .entry("providers")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(invalid)?
            .entry(provider_id)
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(invalid)?;
        if openrouter
            .get("allowed_models")
            .is_some_and(|value| !value.is_null())
        {
            return Ok(false);
        }
        openrouter.insert("allowed_models".into(), serde_json::json!([]));
        write_project_json(&path, &value)?;
        Ok(true)
    }

    /// Pastas de documentação resolvidas contra `root`, na ordem do arquivo.
    /// O espaço vetorial local está ligado? Ausente = sim.
    pub fn space_enabled(&self) -> bool {
        self.space
            .as_ref()
            .and_then(|space| space.enabled)
            .unwrap_or(true)
    }

    pub fn docs_folders(&self, root: &Path) -> Vec<PathBuf> {
        self.docs_folders
            .iter()
            .map(|folder| root.join(folder))
            .collect()
    }

    /// Chave `provider/modelo` usada em `models`.
    ///
    /// `None` quando provider ou modelo está vazio: `"/modelo"` nunca
    /// resolveria na leitura, então gravá-la seria só sujeira no arquivo.
    pub fn model_key(provider: &str, model: &str) -> Option<String> {
        let provider = provider.trim();
        let model = model.trim();
        if provider.is_empty() || model.is_empty() {
            return None;
        }
        Some(format!("{provider}/{model}"))
    }

    /// Grava `models[key].context_window` em `ai.project.json`.
    ///
    /// O merge acontece sobre `serde_json::Value` porque a config ignora
    /// campos desconhecidos: reserializar `ProjectConfig` apagaria o que o
    /// usuário escreveu à mão. `Ok(false)` quando nada foi escrito — entrada
    /// já presente com `context_window`, `key` vazia ou janela zero (zero
    /// desliga a poda e só poluiria o arquivo). Erro de leitura ou parse não
    /// toca no arquivo.
    pub fn record_model_window(
        root: &Path,
        key: &str,
        context_window: usize,
    ) -> Result<bool, ProjectConfigError> {
        let path = project_path(root);
        if key.trim().is_empty() || context_window == 0 {
            return Ok(false);
        }

        let serde_json::Value::Object(mut object) = editable_project(root, &path)? else {
            return Err(ProjectConfigError::NotAnObject { path });
        };

        if !matches!(object.get("models"), Some(serde_json::Value::Object(_))) {
            object.insert(
                "models".to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
        }
        let models = object
            .get_mut("models")
            .and_then(|models| models.as_object_mut())
            .expect("models garantido como objeto acima");

        if !matches!(models.get(key), Some(serde_json::Value::Object(_))) {
            models.insert(
                key.to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
        }
        let entry = models
            .get_mut(key)
            .and_then(|entry| entry.as_object_mut())
            .expect("models[key] garantido como objeto acima");

        // Valor presente (inclusive escrito à mão) é intenção preservada.
        if entry
            .get("context_window")
            .is_some_and(|window| !window.is_null())
        {
            return Ok(false);
        }
        entry.insert(
            "context_window".to_string(),
            serde_json::json!(context_window),
        );

        write_project_json(&path, &serde_json::Value::Object(object))?;
        Ok(true)
    }
}

fn editable_project(root: &Path, path: &Path) -> Result<serde_json::Value, ProjectConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|source| ProjectConfigError::Parse {
            path: path.to_path_buf(),
            source,
        }),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            serde_json::to_value(fallback(root)).map_err(|source| ProjectConfigError::Serialize {
                path: path.to_path_buf(),
                source,
            })
        }
        Err(source) => Err(ProjectConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[derive(Debug, Error)]
pub enum ProjectConfigError {
    #[error("não foi possível ler {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("não foi possível escrever {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("não foi possível serializar {path}: {source}")]
    Serialize {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("JSON inválido em {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path} não tem a forma de um objeto JSON de configuração")]
    NotAnObject { path: PathBuf },
    #[error("name precisa ser não vazio")]
    EmptyName,
    #[error(
        "docs_folders inválido em {path}: {entry:?} precisa ser um caminho relativo ao root, não vazio e sem `..`"
    )]
    InvalidDocsFolder { path: PathBuf, entry: String },
    #[error("lang inválido em {path}: {value:?} precisa ser `pt-BR` ou `en`")]
    InvalidLang { path: PathBuf, value: String },
    #[error(
        "mcp inválido em {path}: o nome do servidor {server:?} precisa casar `[a-z0-9-_]` (minúsculas, sem espaço)"
    )]
    InvalidMcpName { path: PathBuf, server: String },
    #[error(
        "mcp inválido em {path}: `{server}.command` precisa ser não vazio, começando pelo executável do servidor"
    )]
    EmptyMcpCommand { path: PathBuf, server: String },
    #[error(
        "mcp inválido em {path}: `{server}.url` {url:?} precisa começar com `http://` ou `https://`"
    )]
    InvalidMcpUrl {
        path: PathBuf,
        server: String,
        url: String,
    },
    #[error(
        "mcp inválido em {path}: `{server}` usa `type: \"remote\"`, ainda não suportado; declare `type: \"local\"` com `command` (o cliente remoto chega numa fase seguinte)"
    )]
    McpRemoteUnsupported { path: PathBuf, server: String },
}

pub fn project_path(root: &Path) -> PathBuf {
    root.join(PROJECT_FILE)
}

/// Lê a política separadamente para que o fallback de outras configurações
/// do projeto nunca descarte uma restrição explícita.
pub fn read_provider_configs(
    root: &Path,
) -> Result<BTreeMap<String, ProviderConfig>, ProjectConfigError> {
    #[derive(Deserialize)]
    struct ProviderSettings {
        #[serde(default)]
        providers: BTreeMap<String, ProviderConfig>,
    }

    let path = project_path(root);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(source) => return Err(ProjectConfigError::Read { path, source }),
    };
    serde_json::from_str::<ProviderSettings>(&text)
        .map(|settings| settings.providers)
        .map_err(|source| ProjectConfigError::Parse { path, source })
}

#[cfg(test)]
#[test]
fn provider_policy_survives_an_invalid_unrelated_project_setting() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        project_path(dir.path()),
        r#"{"name":"p","docs_folders":["../invalid"],"providers":{"deepseek":{"allowed_models":[]}}}"#,
    )
    .unwrap();

    assert!(read_project(dir.path()).is_err());
    assert_eq!(
        read_provider_configs(dir.path()).unwrap()["deepseek"].allowed_models,
        Some(vec![])
    );
}

#[cfg(test)]
#[test]
fn malformed_provider_policy_is_not_treated_as_absent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        project_path(dir.path()),
        r#"{"name":"p","providers":{"deepseek":{"allowed_models":"deepseek-flash"}}}"#,
    )
    .unwrap();

    assert!(read_provider_configs(dir.path()).is_err());
}

#[cfg(test)]
#[test]
fn openrouter_allowlist_initialization_preserves_project_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = project_path(dir.path());
    let initial = serde_json::json!({
        "name": "project",
        "custom": 42,
        "providers": {
            "openrouter": {"custom": true},
            "deepseek": {"allowed_models": ["deepseek-flash"]}
        }
    });
    std::fs::write(&path, initial.to_string()).unwrap();

    assert!(ProjectConfig::ensure_openrouter_allowed_models(dir.path()).unwrap());
    let mut expected = initial;
    expected["providers"]["openrouter"]["allowed_models"] = serde_json::json!([]);
    let actual: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(actual, expected);

    expected["providers"]["openrouter"]["allowed_models"] =
        serde_json::json!(["anthropic/allowed"]);
    std::fs::write(&path, expected.to_string()).unwrap();
    assert!(!ProjectConfig::ensure_openrouter_allowed_models(dir.path()).unwrap());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        expected.to_string()
    );
    let project = read_project(dir.path()).unwrap();
    assert_eq!(
        project.providers["openrouter"].allowed_models.as_deref(),
        Some(["anthropic/allowed".into()].as_slice())
    );
}

#[test]
fn agent_models_distinguish_missing_from_invalid() {
    let path = Path::new(PROJECT_FILE);
    let config = parse_project(
        r#"{"name":"p","agents":{"explore":{"model":"local/lfm3"},"writer":{"model":null}}}"#,
        path,
    )
    .unwrap();
    assert_eq!(config.agent_model("explore"), Ok(Some("local/lfm3")));
    assert!(config.agent_model("writer").is_err());
    assert_eq!(
        serde_json::to_value(&config).unwrap()["agents"]["explore"]["model"],
        "local/lfm3",
    );
    for (text, valid) in [
        (r#"{"name":"p","agents":{"writer":{"model":42}}}"#, false),
        (r#"{"name":"p","agents":{"writer":{}}}"#, true),
        (r#"{"name":"p","agents":{}}"#, true),
        (r#"{"name":"p"}"#, true),
        (r#"{"name":"p","agents":null}"#, false),
    ] {
        let config = parse_project(text, path).unwrap();
        if valid {
            assert_eq!(config.agent_model("writer"), Ok(None));
        } else {
            assert!(config.agent_model("writer").is_err());
        }
    }
}

pub fn parse_project(text: &str, path: &Path) -> Result<ProjectConfig, ProjectConfigError> {
    fn normalize_docs_folders(
        path: &Path,
        entries: &[String],
    ) -> Result<Vec<String>, ProjectConfigError> {
        use std::path::Component;

        let invalid = |entry: &String| ProjectConfigError::InvalidDocsFolder {
            path: path.to_path_buf(),
            entry: entry.clone(),
        };
        let mut folders: Vec<String> = Vec::with_capacity(entries.len());
        for entry in entries {
            let candidate = Path::new(entry.trim());
            if candidate.as_os_str().is_empty() || candidate.is_absolute() {
                return Err(invalid(entry));
            }
            if candidate.components().any(|component| {
                matches!(
                    component,
                    Component::Prefix(_) | Component::RootDir | Component::ParentDir
                )
            }) {
                return Err(invalid(entry));
            }
            let normalized = candidate
                .components()
                .filter(|component| !matches!(component, Component::CurDir))
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if normalized.is_empty() {
                return Err(invalid(entry));
            }
            if !folders.contains(&normalized) {
                folders.push(normalized);
            }
        }
        // Lista ausente ou vazia usa o default do projeto: `docs/`.
        if folders.is_empty() {
            return Ok(vec![DEFAULT_DOCS_FOLDER.to_string()]);
        }
        Ok(folders)
    }

    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|source| ProjectConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    // `lang` é validado aqui, e não pelo serde, para o erro carregar o caminho
    // do arquivo e o valor recusado, como em `docs_folders`.
    if let Some(raw) = value.get("lang").filter(|raw| !raw.is_null()) {
        let raw = match raw {
            serde_json::Value::String(raw) => raw.clone(),
            other => other.to_string(),
        };
        if Lang::parse(&raw).is_none() {
            return Err(ProjectConfigError::InvalidLang {
                path: path.to_path_buf(),
                value: raw,
            });
        }
    }
    let parsed: ProjectConfig =
        serde_json::from_value(value).map_err(|source| ProjectConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    if parsed.name.trim().is_empty() {
        return Err(ProjectConfigError::EmptyName);
    }
    let docs_folders = normalize_docs_folders(path, &parsed.docs_folders)?;
    validate_mcp(path, &parsed.mcp)?;
    Ok(ProjectConfig {
        docs_folders,
        ..parsed
    })
}

/// Valida a seção `mcp` antes de qualquer servidor ser spawnado.
///
/// Nome, `command` e transporte são recusados citando o servidor e o caminho
/// do arquivo; `env` e `headers` nunca entram na mensagem.
fn validate_mcp(
    path: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
) -> Result<(), ProjectConfigError> {
    for (server, config) in servers {
        if server.is_empty()
            || !server
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err(ProjectConfigError::InvalidMcpName {
                path: path.to_path_buf(),
                server: server.clone(),
            });
        }
        match config {
            McpServerConfig::Local { command, .. } => {
                if command.is_empty() || command[0].trim().is_empty() {
                    return Err(ProjectConfigError::EmptyMcpCommand {
                        path: path.to_path_buf(),
                        server: server.clone(),
                    });
                }
            }
            McpServerConfig::Remote { url, .. } => {
                let remote = url.trim();
                let rest = remote
                    .strip_prefix("https://")
                    .or_else(|| remote.strip_prefix("http://"));
                // A URL é checada antes do transporte: a entrada quebrada é
                // recusada pelo defeito real, não pela fase.
                if rest.map(str::is_empty).unwrap_or(true) {
                    return Err(ProjectConfigError::InvalidMcpUrl {
                        path: path.to_path_buf(),
                        server: server.clone(),
                        url: url.clone(),
                    });
                }
                return Err(ProjectConfigError::McpRemoteUnsupported {
                    path: path.to_path_buf(),
                    server: server.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Lê só a configuração pública do acervo; não cria defaults ou arquivos.
pub fn read_docs_folders(root: &tupi_tools::ScopedDocsRoot) -> anyhow::Result<Vec<PathBuf>> {
    use std::io::Read;

    #[derive(Deserialize)]
    struct Documentation {
        #[serde(default)]
        docs_folders: Vec<PathBuf>,
    }
    let file = match root.open_regular(Path::new(PROJECT_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_CONFIG_BYTES, "ai.project.json excede 1 MiB");
    let config: Documentation = serde_json::from_slice(&bytes)?;
    config.docs_folders.into_iter().map(|folder| {
        anyhow::ensure!(
            !folder.as_os_str().is_empty()
                && folder.components().all(|part| matches!(part, std::path::Component::Normal(_))),
            "docs_folders deve listar pastas relativas dentro do projeto"
        );
        Ok(root.path().join(folder))
    }).collect()
}

pub fn read_project(root: &Path) -> Result<ProjectConfig, ProjectConfigError> {
    let path = project_path(root);
    let text = std::fs::read_to_string(&path).map_err(|source| ProjectConfigError::Read {
        path: path.clone(),
        source,
    })?;
    parse_project(&text, &path)
}

pub fn load_or_create(root: &Path) -> ProjectConfig {
    let path = project_path(root);
    match read_project(root) {
        Ok(config) => crate::lang::record(&path, config),
        Err(ProjectConfigError::Read { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            let config = fallback(root);
            if let Err(error) = write_project(&path, &config) {
                tracing::warn!(%error, "não foi possível criar a configuração do projeto");
            }
            config
        }
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "configuração do projeto indisponível; usando o nome da pasta"
            );
            let mut config = fallback(root);
            // Um erro em outro campo não apaga uma escolha explícita.
            // Se não dá para ler o JSON, também não dá para presumir ausência.
            config.agents = match std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            {
                Some(serde_json::Value::Object(mut fields)) => fields.remove("agents"),
                _ => Some(serde_json::Value::Null),
            };
            config
        }
    }
}

fn fallback(root: &Path) -> ProjectConfig {
    ProjectConfig {
        name: fallback_name(root),
        lang: Some(Lang::from_system()),
        docs_folders: vec![DEFAULT_DOCS_FOLDER.to_string()],
        models: Default::default(),
        agents: None,
        providers: BTreeMap::new(),
        dashboard_web_port: None,
        space: None,
        archive: None,
        mcp: BTreeMap::new(),
    }
}

fn fallback_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| FALLBACK_NAME.to_string())
}

fn write_project(path: &Path, config: &ProjectConfig) -> Result<(), ProjectConfigError> {
    write_project_json(path, config)
}

fn write_project_json(path: &Path, config: &impl Serialize) -> Result<(), ProjectConfigError> {
    let mut text =
        serde_json::to_string_pretty(config).map_err(|source| ProjectConfigError::Serialize {
            path: path.to_path_buf(),
            source,
        })?;
    text.push('\n');
    std::fs::write(path, text).map_err(|source| ProjectConfigError::Write {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::tempdir;

    fn folder(dir: &Path) -> String {
        dir.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn an_invalid_unrelated_setting_does_not_discard_explicit_agent_models() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(
            &path,
            r#"{"name":"p","docs_folders":["../invalid"],"agents":{"writer":{"model":"test-api/modelo"}}}"#,
        )
        .unwrap();
        assert!(read_project(dir.path()).is_err());
        let config = load_or_create(dir.path());
        assert_eq!(config.agent_model("writer"), Ok(Some("test-api/modelo")));
        assert_eq!(config.agent_model("explore"), Ok(None));
        std::fs::write(&path, "{").unwrap();
        assert!(load_or_create(dir.path()).agent_model("writer").is_err());
    }

    #[test]
    fn a_missing_file_is_created_with_the_folder_name() {
        let dir = tempdir().unwrap();
        let config = load_or_create(dir.path());
        assert_eq!(config.name, folder(dir.path()));
        assert_eq!(config.docs_folders, vec!["docs".to_string()]);
        assert_eq!(config.lang, Some(Lang::from_system()));
        let text = std::fs::read_to_string(project_path(dir.path())).unwrap();
        assert_eq!(
            text,
            format!("{}\n", serde_json::to_string_pretty(&config).unwrap())
        );
    }

    #[test]
    fn a_missing_file_gains_the_model_window_of_the_key() {
        let dir = tempdir().unwrap();
        let key = "anthropic/claude";
        assert!(ProjectConfig::record_model_window(dir.path(), key, 4096).unwrap());

        let text = std::fs::read_to_string(project_path(dir.path())).unwrap();
        assert!(text.ends_with('\n'));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["models"][key]["context_window"],
            serde_json::json!(4096)
        );

        let config = read_project(dir.path()).unwrap();
        assert_eq!(config.name, folder(dir.path()));
        assert_eq!(config.models[key].context_window, Some(4096));
    }

    #[test]
    fn recording_a_window_keeps_unknown_fields_and_other_entries() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(
            &path,
            r#"{
  "name": "projeto",
  "future": 1,
  "docs_folders": ["docs"],
  "models": {"openai/gpt": {"context_window": 8192}}
}"#,
        )
        .unwrap();

        assert!(ProjectConfig::record_model_window(dir.path(), "anthropic/claude", 4096).unwrap());

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["name"], serde_json::json!("projeto"));
        assert_eq!(value["future"], serde_json::json!(1));
        assert_eq!(value["docs_folders"], serde_json::json!(["docs"]));
        assert_eq!(
            value["models"]["openai/gpt"]["context_window"],
            serde_json::json!(8192)
        );
        assert_eq!(
            value["models"]["anthropic/claude"]["context_window"],
            serde_json::json!(4096)
        );

        let config = read_project(dir.path()).unwrap();
        assert_eq!(config.name, "projeto");
        assert_eq!(
            config.docs_folders(dir.path()),
            vec![dir.path().join("docs")]
        );
        assert_eq!(config.models["openai/gpt"].context_window, Some(8192));
        assert_eq!(config.models["anthropic/claude"].context_window, Some(4096));
    }

    #[test]
    fn an_existing_window_and_a_zero_default_are_left_untouched() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        let original = "{\n  \"models\": {\n    \"anthropic/claude\": {\n      \"context_window\": 1024\n    }\n  }\n}\n";
        std::fs::write(&path, original).unwrap();

        // Valor já preenchido pelo usuário nunca é sobrescrito.
        assert!(!ProjectConfig::record_model_window(dir.path(), "anthropic/claude", 4096).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // Janela zero desliga a poda: não cria entrada nenhuma.
        assert!(!ProjectConfig::record_model_window(dir.path(), "openai/gpt", 0).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn an_empty_provider_or_model_is_refused() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());

        for (provider, model) in [("", "model_2"), ("prov_b", ""), ("   ", "model_2")] {
            assert_eq!(ProjectConfig::model_key(provider, model), None);
            let key = ProjectConfig::model_key(provider, model).unwrap_or_default();
            assert!(!ProjectConfig::record_model_window(dir.path(), &key, 4096).unwrap());
            assert!(
                !path.exists(),
                "chave vazia não pode criar nem tocar o arquivo"
            );
        }

        assert_eq!(
            ProjectConfig::model_key("prov_b", "model_2").as_deref(),
            Some("prov_b/model_2")
        );
    }

    #[test]
    fn an_existing_file_wins() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(&path, r#"{"name":"outro","lang":"en"}"#).unwrap();
        assert_eq!(load_or_create(dir.path()).name, "outro");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"name":"outro","lang":"en"}"#
        );
    }

    #[test]
    fn an_invalid_file_falls_back_without_overwriting() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(&path, "{").unwrap();
        assert_eq!(load_or_create(dir.path()).name, folder(dir.path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
    }

    #[test]
    fn an_empty_name_falls_back() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(&path, r#"{"name":"   "}"#).unwrap();
        assert_eq!(load_or_create(dir.path()).name, folder(dir.path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"name":"   "}"#);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let dir = tempdir().unwrap();
        std::fs::write(project_path(dir.path()), r#"{"name":"x","future":true}"#).unwrap();
        assert_eq!(load_or_create(dir.path()).name, "x");
    }

    #[test]
    fn a_root_without_a_file_name_uses_the_fallback() {
        assert_eq!(fallback_name(Path::new("/")), "project");
    }

    #[test]
    fn an_invalid_file_is_not_rewritten_by_a_recorded_window() {
        let dir = tempdir().unwrap();
        let path = project_path(dir.path());
        let original = "{\n  \"models\": {\n";
        std::fs::write(&path, original).unwrap();

        let result = ProjectConfig::record_model_window(dir.path(), "anthropic/claude", 4096);
        assert!(
            result.is_err(),
            "JSON inválido precisa voltar como erro, não como sucesso: {result:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
}

#[cfg(test)]
mod dashboard_port_tests {
    use super::*;

    fn config(text: &str) -> ProjectConfig {
        parse_project(text, Path::new("ai.project.json")).unwrap()
    }

    #[test]
    fn dashboard_web_port_is_read_when_present() {
        let parsed = config(r#"{"name":"tupi-cli","dashboard_web_port":7788}"#);
        assert_eq!(parsed.dashboard_web_port, Some(7788));
    }

    #[test]
    fn dashboard_web_port_is_absent_by_default() {
        let parsed = config(r#"{"name":"tupi-cli"}"#);
        assert_eq!(parsed.dashboard_web_port, None);
    }

    #[test]
    fn a_port_out_of_range_is_refused() {
        assert!(
            parse_project(
                r#"{"name":"tupi-cli","dashboard_web_port":70000}"#,
                Path::new("ai.project.json")
            )
            .is_err()
        );
    }

    #[test]
    fn an_absent_port_is_not_written_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai.project.json");
        let parsed = config(r#"{"name":"tupi-cli"}"#);
        write_project(&path, &parsed).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("dashboard_web_port"), "texto: {text}");
    }
}

#[test]
fn space_is_enabled_by_default() {
    assert!(config(r#"{"name":"x"}"#).space_enabled());
}

#[test]
fn space_can_be_disabled_in_the_project_file() {
    assert!(!config(r#"{"name":"x","space":{"enabled":false}}"#).space_enabled());
}

#[cfg(test)]
fn config(text: &str) -> ProjectConfig {
    parse_project(text, Path::new("ai.project.json")).unwrap()
}

#[cfg(test)]
mod mcp_config_tests {
    use super::*;

    fn project(text: &str) -> ProjectConfig {
        parse_project(text, Path::new("ai.project.json")).unwrap()
    }

    #[test]
    fn an_absent_mcp_section_is_an_empty_map() {
        assert!(project(r#"{"name":"p"}"#).mcp.is_empty());
    }

    #[test]
    fn a_local_server_parses_with_its_defaults() {
        let config = project(
            r#"{"name":"p","mcp":{"filesystem":{"type":"local","command":["npx","-y","server-fs","."],"read_only":true}}}"#,
        );
        assert_eq!(
            config.mcp.get("filesystem"),
            Some(&McpServerConfig::Local {
                command: vec!["npx".into(), "-y".into(), "server-fs".into(), ".".into()],
                env: BTreeMap::new(),
                enabled: true,
                read_only: true,
            })
        );
        assert!(config.mcp["filesystem"].read_only());
    }

    #[test]
    fn a_disabled_server_keeps_its_env() {
        let config = project(
            r#"{"name":"p","mcp":{"git":{"type":"local","command":["mcp-git"],"enabled":false,"env":{"TOKEN":"s3cr3t"}}}}"#,
        );
        let server = &config.mcp["git"];
        assert!(!server.enabled());
        assert_eq!(
            server,
            &McpServerConfig::Local {
                command: vec!["mcp-git".into()],
                env: BTreeMap::from([("TOKEN".to_string(), "s3cr3t".to_string())]),
                enabled: false,
                read_only: false,
            }
        );
    }

    #[test]
    fn an_unknown_field_inside_a_server_is_ignored() {
        let config = project(
            r#"{"name":"p","mcp":{"fs":{"type":"local","command":["true"],"future":true}}}"#,
        );
        assert_eq!(
            config.mcp["fs"],
            McpServerConfig::Local {
                command: vec!["true".into()],
                env: BTreeMap::new(),
                enabled: true,
                read_only: false,
            }
        );
    }

    fn refusal(text: &str) -> String {
        parse_project(text, Path::new("ai.project.json"))
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn a_local_server_without_a_command_is_refused() {
        let message = refusal(r#"{"name":"p","mcp":{"fs":{"type":"local","command":[]}}}"#);
        assert!(message.contains("fs"), "{message}");
        assert!(message.contains("ai.project.json"), "{message}");
    }

    #[test]
    fn a_server_name_with_a_space_or_uppercase_is_refused() {
        for name in ["meu servidor", "Sentry", "sentry/sse"] {
            let text = format!(
                r#"{{"name":"p","mcp":{{"{name}":{{"type":"local","command":["true"]}}}}}}"#
            );
            let message = refusal(&text);
            assert!(message.contains(name), "{message}");
            assert!(message.contains("ai.project.json"), "{message}");
        }
    }

    #[test]
    fn a_remote_server_is_refused_with_a_teaching_message() {
        let message = refusal(
            r#"{"name":"p","mcp":{"sentry":{"type":"remote","url":"https://mcp.sentry.dev/sse"}}}"#,
        );
        assert!(message.contains("sentry"), "{message}");
        assert!(message.contains("ai.project.json"), "{message}");
        assert!(message.contains("local"), "{message}");
        assert!(message.contains("ainda não suportado"), "{message}");
    }

    #[test]
    fn a_remote_url_that_is_not_http_is_refused() {
        for url in ["ftp://example.com/sse", "mcp.sentry.dev/sse", "https://"] {
            let text = format!(
                r#"{{"name":"p","mcp":{{"sentry":{{"type":"remote","url":"{url}"}}}}}}"#
            );
            let message = refusal(&text);
            assert!(message.contains("sentry"), "{message}");
            assert!(message.contains("ai.project.json"), "{message}");
            assert!(message.contains(url), "{message}");
        }
    }

    #[test]
    fn a_refusal_never_echoes_credentials() {
        let text =
            r#"{"name":"p","mcp":{"git":{"type":"local","command":[],"env":{"TOKEN":"s3cr3t"}}}}"#;
        let message = refusal(text);
        assert!(!message.contains("s3cr3t"), "{message}");
        assert!(!message.contains("TOKEN"), "{message}");
    }

    #[test]
    fn a_recorded_model_window_keeps_the_mcp_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(
            &path,
            r#"{
  "name": "projeto",
  "mcp": {
    "filesystem": {
      "type": "local",
      "command": ["npx", "-y", "server-fs", "."],
      "env": {"TOKEN": "s3cr3t"},
      "enabled": false,
      "read_only": true
    }
  },
  "models": {"openai/gpt": {"context_window": 8192}}
}"#,
        )
        .unwrap();

        assert!(ProjectConfig::record_model_window(dir.path(), "anthropic/claude", 4096).unwrap());

        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["mcp"],
            serde_json::json!({
                "filesystem": {
                    "type": "local",
                    "command": ["npx", "-y", "server-fs", "."],
                    "env": {"TOKEN": "s3cr3t"},
                    "enabled": false,
                    "read_only": true
                }
            })
        );
        assert_eq!(
            value["models"]["anthropic/claude"]["context_window"],
            serde_json::json!(4096)
        );

        let config = read_project(dir.path()).unwrap();
        assert_eq!(
            config.mcp["filesystem"],
            McpServerConfig::Local {
                command: vec!["npx".into(), "-y".into(), "server-fs".into(), ".".into()],
                env: BTreeMap::from([("TOKEN".to_string(), "s3cr3t".to_string())]),
                enabled: false,
                read_only: true,
            }
        );
    }

    #[test]
    fn a_written_config_keeps_the_mcp_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = project_path(dir.path());
        std::fs::write(
            &path,
            r#"{"name":"projeto","mcp":{"fs":{"type":"local","command":["true"]}}}"#,
        )
        .unwrap();

        let config = read_project(dir.path()).unwrap();
        write_project(&path, &config).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["mcp"],
            serde_json::json!({"fs": {"type": "local", "command": ["true"]}})
        );
        assert_eq!(read_project(dir.path()).unwrap(), config);
    }
}
