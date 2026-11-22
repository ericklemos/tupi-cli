use std::path::{Path, PathBuf};

use anyhow::Context;
use tupi_acp::AgentId;

mod acp_boot;
mod install;
mod lang;
mod mcp_docs;
mod project_config;
mod telemetry_report;

#[cfg(test)]
mod agents_config;
#[cfg(test)]
mod config;
#[cfg(test)]
mod docs_scaffold;
#[cfg(test)]
mod local_models;
#[cfg(test)]
mod prompt_config;
#[cfg(test)]
mod startup;
#[cfg(test)]
mod startup_target;
#[cfg(test)]
mod subagents;
#[cfg(test)]
mod thinking;
#[cfg(test)]
mod token;
#[cfg(test)]
mod tool_config;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const HELP: &str = "\
Uso: tupi [--agent codex|opencode]

Sem argumentos, abra a TUI e use /acp para escolher um agente detectado.
  tupi install          Configura a integração com o shell.
  tupi telemetry        Exibe o relatório de telemetria local.
  tupi feedback pull    Exporta o JSONL e limpa o log após escrever a saída.
  tupi help             Exibe esta ajuda.";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    match argv.get(1).map(String::as_str) {
        Some("help" | "--help" | "-h") => {
            println!("{HELP}");
            return Ok(());
        }
        Some("install") => return install::run(&argv[2..]),
        Some("feedback") => {
            if !matches!(&argv[2..], [action] if action == "pull") {
                anyhow::bail!("uso: tupi feedback pull");
            }
            let root = tool_root()?;
            let log = tupi_domain::memory::feedback_path(&root);
            if let Ok(log) = same_file::Handle::from_path(&log)
                && same_file::Handle::stdout().context("falha ao acessar o stdout")? == log
            {
                anyhow::bail!("o stdout não pode apontar para o próprio log de feedback");
            }
            return tupi_domain::memory::pull_feedback(&root, &mut std::io::stdout().lock())
                .context("falha ao coletar os feedbacks locais");
        }
        Some("__mcp-docs") => {
            let [root] = &argv[2..] else {
                anyhow::bail!("diretório de documentação ausente");
            };
            let root = Path::new(root);
            anyhow::ensure!(
                root.is_absolute(),
                "diretório de documentação precisa ser absoluto"
            );
            return mcp_docs::serve(
                &root.canonicalize()?,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            );
        }
        Some("transcribe") => {
            anyhow::bail!(
                "o subcomando `transcribe` foi removido (docs/decisions/0012-ggml-duplicado.md)"
            );
        }
        _ => {}
    }
    if let Some(args) = telemetry_report::subcommand(&argv) {
        let default_path = tool_root()?.join(".agents/tupi/debug/telemetry.jsonl");
        std::process::exit(telemetry_report::run(args, &default_path)?);
    }

    let agent = parse_agent(&argv[1..])?;
    acp_boot::run(tool_root()?, state_dir(), agent).await
}

fn parse_agent(args: &[String]) -> anyhow::Result<Option<AgentId>> {
    match args {
        [] => Ok(None),
        [flag, id] if flag == "--agent" => AgentId::parse(id)
            .map(Some)
            .with_context(|| format!("ACP desconhecido: {id}. Use codex ou opencode.")),
        [flag] if flag == "--agent" => anyhow::bail!("--agent exige codex ou opencode"),
        [flag, ..] if flag == "--web" || flag == "--web-port" => {
            anyhow::bail!("o dashboard web não está disponível no modo ACP")
        }
        _ => anyhow::bail!("argumentos não reconhecidos; use tupi help"),
    }
}

fn tool_root() -> anyhow::Result<PathBuf> {
    std::env::current_dir()
        .context("não foi possível obter o diretório atual")?
        .canonicalize()
        .context("não foi possível resolver o diretório atual")
}

fn state_dir() -> PathBuf {
    if let Some(directory) = std::env::var_os("XDG_STATE_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(directory).join("tupi");
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| ".".into());
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("tupi")
}
