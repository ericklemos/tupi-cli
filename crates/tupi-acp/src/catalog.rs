use std::{ffi::OsStr, path::Path};

use crate::ProcessSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentId {
    Codex,
    OpenCode,
}

impl AgentId {
    const ALL: [Self; 2] = [Self::Codex, Self::OpenCode];

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.as_str() == id)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }

    pub const fn installation(self) -> &'static str {
        match self {
            Self::Codex => "Codex ACP: npm install -g @agentclientprotocol/codex-acp",
            Self::OpenCode => "OpenCode: https://opencode.ai/download",
        }
    }

    pub const fn authentication(self) -> &'static str {
        match self {
            Self::Codex => "Faça login no Codex fora do Tupi (codex login).",
            Self::OpenCode => "Faça login fora do Tupi (opencode auth login).",
        }
    }

    fn executable(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Codex, false) => "codex-acp",
            (Self::OpenCode, false) => "opencode",
            (Self::Codex, true) => "codex-acp.exe",
            (Self::OpenCode, true) => "opencode.exe",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedAgent {
    pub id: AgentId,
    pub process: ProcessSpec,
}

pub fn detect(path: &OsStr) -> Vec<DetectedAgent> {
    AgentId::ALL
        .into_iter()
        .filter_map(|id| {
            let executable = std::env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(id.executable()))
                .find(|file| is_executable(file))?;
            let args = match id {
                AgentId::Codex => Vec::new(),
                AgentId::OpenCode => vec!["acp".into()],
            };
            Some(DetectedAgent {
                id,
                process: ProcessSpec { executable, args },
            })
        })
        .collect()
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn executable(path: &std::path::Path) {
        fs::write(path, "#!/bin/sh\ntouch \"$0.started\"\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn detects_only_supported_executables_without_running_them() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert!(detect(&path).is_empty());
        fs::write(first.path().join("opencode"), "not executable").unwrap();
        executable(&second.path().join("opencode"));
        executable(&second.path().join("unknown-acp"));
        let agents = detect(&path);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].id, AgentId::OpenCode);
        assert_eq!(agents[0].process.executable, second.path().join("opencode"));
        assert_eq!(agents[0].process.args, ["acp"]);
        executable(&first.path().join("codex-acp"));
        executable(&second.path().join("codex-acp"));
        let agents = detect(&path);
        assert_eq!(agents.len(), 2);
        let codex = agents
            .iter()
            .find(|agent| agent.id == AgentId::Codex)
            .unwrap();
        assert_eq!(codex.process.executable, first.path().join("codex-acp"));
        assert!(codex.process.args.is_empty());
        assert!(!first.path().join("codex-acp.started").exists());
        assert!(!second.path().join("opencode.started").exists());
    }
}
