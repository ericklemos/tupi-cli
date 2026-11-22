use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use tupi_acp::{AcpError, AgentId, DetectedAgent, McpStdio, detect};
use tupi_kernel::agent::AgentSession;
use tupi_tui::acp::AgentBackend;

struct Runtime {
    root: PathBuf,
    state: PathBuf,
    tupi: PathBuf,
}

fn agents_on_path() -> Vec<DetectedAgent> {
    std::env::var_os("PATH").map_or_else(Vec::new, |path| detect(&path))
}

#[async_trait::async_trait]
impl AgentBackend for Runtime {
    fn available(&self) -> Vec<String> {
        agents_on_path()
            .iter()
            .map(|agent| agent.id.as_str().to_owned())
            .collect()
    }

    async fn open(&self, id: &str) -> Result<AgentSession, String> {
        let id = AgentId::parse(id).ok_or_else(|| "agente desconhecido".to_owned())?;
        let agent = agents_on_path()
            .into_iter()
            .find(|agent| agent.id == id)
            .ok_or_else(|| format!("executável não encontrado no PATH. {}", id.installation()))?;
        let docs = McpStdio {
            executable: self.tupi.clone(),
            args: vec!["__mcp-docs".into(), self.root.as_os_str().to_owned()],
        };
        tupi_acp::open(agent.process, &self.root, docs)
            .await
            .map_err(|error| {
                if matches!(error, AcpError::AuthRequired) {
                    format!("{error}. {}", id.authentication())
                } else {
                    error.to_string()
                }
            })
    }

    fn remember(&self, id: &str) -> Result<(), String> {
        let id = AgentId::parse(id).ok_or_else(|| "agente desconhecido".to_owned())?;
        save_preference(&self.state, &self.root, id)
            .map_err(|error| format!("não foi possível salvar a preferência ACP: {error}"))
    }
}

pub async fn run(root: PathBuf, state: PathBuf, cli: Option<AgentId>) -> anyhow::Result<()> {
    let mut notices = Vec::new();
    let saved = if cli.is_none() {
        match load_preference(&state, &root) {
            Ok(agent) => agent,
            Err(error) => {
                notices.push(error.to_string());
                None
            }
        }
    } else {
        None
    };
    let initial = initial_agent(cli, saved, &agents_on_path());
    if initial.is_none()
        && let Some(id) = cli.or(saved)
    {
        notices.push(format!(
            "ACP {} indisponível no PATH. {}",
            id.as_str(),
            id.installation()
        ));
    }
    if tupi_tools::ScopedDocsRoot::open_root(&root)
        .map_err(anyhow::Error::from)
        .and_then(|root| crate::project_config::read_docs_folders(&root))
        .is_err()
    {
        notices.push("tupi-docs indisponível: confira docs_folders em ai.project.json.".into());
    }
    let tupi =
        std::env::current_exe().context("não foi possível localizar o binário para tupi-docs")?;
    tupi_tui::acp::run(
        Arc::new(Runtime { root, state, tupi }),
        initial.map(|id| id.as_str().to_owned()),
        notices,
    )
    .await
}

fn preference_path(state_dir: &Path, root: &Path) -> PathBuf {
    state_dir.join("acp").join(tupi_tools::repo_key(root))
}

pub fn load_preference(state_dir: &Path, root: &Path) -> anyhow::Result<Option<AgentId>> {
    let path = preference_path(state_dir, root);
    let value = match std::fs::read_to_string(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("não foi possível ler a preferência ACP"),
    };
    AgentId::parse(value.trim())
        .map(Some)
        .context("preferência ACP inválida")
}

pub fn save_preference(state_dir: &Path, root: &Path, agent: AgentId) -> anyhow::Result<()> {
    let path = preference_path(state_dir, root);
    let dir = state_dir.join("acp");
    std::fs::create_dir_all(&dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(temporary, "{}", agent.as_str())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

pub fn initial_agent(
    cli: Option<AgentId>,
    saved: Option<AgentId>,
    detected: &[DetectedAgent],
) -> Option<AgentId> {
    cli.or(saved)
        .filter(|id| detected.iter().any(|agent| agent.id == *id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tupi_acp::ProcessSpec;

    #[test]
    fn preference_is_local_and_root_scoped() {
        let state = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(load_preference(state.path(), a.path()).unwrap(), None);
        save_preference(state.path(), a.path(), AgentId::Codex).unwrap();
        assert_eq!(
            load_preference(state.path(), a.path()).unwrap(),
            Some(AgentId::Codex)
        );
        assert_eq!(load_preference(state.path(), b.path()).unwrap(), None);
        assert_eq!(a.path().read_dir().unwrap().count(), 0);
        let pref = state
            .path()
            .join("acp")
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        std::fs::write(pref.path(), b"corrupt").unwrap();
        assert!(load_preference(state.path(), a.path()).is_err());
        save_preference(state.path(), a.path(), AgentId::OpenCode).unwrap();
        assert_eq!(
            load_preference(state.path(), a.path()).unwrap(),
            Some(AgentId::OpenCode)
        );
    }

    #[test]
    fn initial_selection_never_substitutes() {
        let detected = [DetectedAgent {
            id: AgentId::OpenCode,
            process: ProcessSpec {
                executable: "/usr/bin/opencode".into(),
                args: vec!["acp".into()],
            },
        }];
        assert_eq!(initial_agent(None, None, &detected), None);
        assert_eq!(initial_agent(None, Some(AgentId::Codex), &detected), None);
        assert_eq!(
            initial_agent(Some(AgentId::OpenCode), Some(AgentId::Codex), &detected),
            Some(AgentId::OpenCode)
        );
        assert_eq!(
            initial_agent(Some(AgentId::Codex), Some(AgentId::OpenCode), &detected),
            None
        );
    }
}
