use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::Context;
use tupi_acp::{AgentId, DetectedAgent};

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
