use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use tupi_kernel::agent::{AgentCommand, AgentEvent, AgentSession, PermissionOption};

const START_LIMIT: Duration = Duration::from_secs(15);
const CANCEL_LIMIT: Duration = Duration::from_secs(5);
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug)]
pub struct McpStdio {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("não foi possível iniciar o agente ACP: {0}")]
    Spawn(io::Error),
    #[error("erro de comunicação ACP: {0}")]
    Io(#[from] io::Error),
    #[error("protocolo ACP: {0}")]
    Protocol(&'static str),
    #[error("o agente ACP exige autenticação; faça login no agente antes de continuar")]
    AuthRequired,
    #[error("o agente ACP encerrou a conexão")]
    Disconnected,
    #[error("o agente ACP não respondeu a tempo ({0})")]
    Timeout(&'static str),
    #[error("o agente ACP recusou a operação (código {0})")]
    Remote(i64),
}

struct Wire {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl Wire {
    async fn send(&mut self, value: Value) -> Result<(), AcpError> {
        let mut bytes = serde_json::to_vec(&value)
            .map_err(|_| AcpError::Protocol("não foi possível codificar a mensagem"))?;
        bytes.push(b'\n');
        timeout(CANCEL_LIMIT, self.input.write_all(&bytes))
            .await
            .map_err(|_| AcpError::Timeout("escrita no processo"))??;
        Ok(())
    }

    async fn read(&mut self) -> Result<Value, AcpError> {
        let line = self
            .output
            .next_line()
            .await?
            .ok_or(AcpError::Disconnected)?;
        let message: Value = serde_json::from_str(&line)
            .map_err(|_| AcpError::Protocol("mensagem JSON inválida"))?;
        if message["jsonrpc"] != "2.0" {
            return Err(AcpError::Protocol("mensagem sem JSON-RPC 2.0"));
        }
        Ok(message)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64, AcpError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    async fn setup_request(
        &mut self,
        method: &str,
        params: Value,
        notices: &mut Vec<(String, AgentEvent)>,
    ) -> Result<Value, AcpError> {
        let id = self.request(method, params).await?;
        loop {
            let message = self.read().await?;
            if let Some(method) = message["method"].as_str() {
                if let Some(id) = message.get("id") {
                    self.unavailable(method, id.clone()).await?;
                } else if method == "session/update"
                    && let Some((id, event)) = parse_notice(&message["params"])
                    && notices.len() < 32
                {
                    notices.push((id.to_owned(), event));
                }
            } else if message["id"] == id {
                return reply(&message).cloned();
            }
        }
    }

    async fn unavailable(&mut self, method: &str, id: Value) -> Result<(), AcpError> {
        if method == "session/request_permission" {
            self.permission(id, None).await
        } else {
            self.send(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "Method not found"}
            }))
            .await
        }
    }

    async fn permission(&mut self, id: Value, selected: Option<String>) -> Result<(), AcpError> {
        let outcome = match selected {
            Some(option) => json!({"outcome": "selected", "optionId": option}),
            None => json!({"outcome": "cancelled"}),
        };
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
            .await
    }
}

fn reply(message: &Value) -> Result<&Value, AcpError> {
    match message["error"]["code"].as_i64() {
        Some(-32000) => Err(AcpError::AuthRequired),
        Some(code) => Err(AcpError::Remote(code)),
        None => message
            .get("result")
            .ok_or(AcpError::Protocol("resposta sem resultado")),
    }
}

pub async fn open(spec: ProcessSpec, cwd: &Path, docs: McpStdio) -> Result<AgentSession, AcpError> {
    let cwd_text = cwd
        .to_str()
        .filter(|_| cwd.is_absolute())
        .ok_or(AcpError::Protocol(
            "o diretório precisa ser absoluto e UTF-8",
        ))?;
    let mcp_path = docs
        .executable
        .to_str()
        .filter(|_| docs.executable.is_absolute())
        .ok_or(AcpError::Protocol(
            "o executável MCP precisa ser absoluto e UTF-8",
        ))?;
    let mcp_args = docs
        .args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
        .ok_or(AcpError::Protocol("argumento MCP não é UTF-8"))?;
    let mut child = Command::new(spec.executable)
        .args(spec.args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(AcpError::Spawn)?;
    let mut wire = Wire {
        input: child.stdin.take().expect("stdin configurado"),
        output: BufReader::new(child.stdout.take().expect("stdout configurado")).lines(),
        next_id: 1,
    };
    let mut early_notices = Vec::new();
    let session = timeout(START_LIMIT, async {
        let initialized = wire
            .setup_request(
                "initialize",
                json!({
                    "protocolVersion": 1, "clientCapabilities": {"session": {"notices": {}}}
                }),
                &mut early_notices,
            )
            .await?;
        if initialized["protocolVersion"] != 1 {
            return Err(AcpError::Protocol(
                "versão do agente incompatível com ACP v1",
            ));
        }
        let created = wire.setup_request("session/new", json!({
            "cwd": cwd_text,
            "mcpServers": [{"name": "tupi-docs", "command": mcp_path, "args": mcp_args, "env": []}]
        }), &mut early_notices).await?;
        created["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(AcpError::Protocol("sessão sem identificador"))
    })
    .await
    .unwrap_or(Err(AcpError::Timeout("abertura da sessão")));
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            shutdown(wire, child).await;
            return Err(error);
        }
    };
    let (commands, input) = mpsc::channel(32);
    let (output, events) = mpsc::channel(128);
    for (session_id, event) in early_notices {
        if session_id == session {
            let _ = output.try_send(event);
        }
    }
    tokio::spawn(async move {
        let result = interact(&mut wire, &session, input, &output).await;
        shutdown(wire, child).await;
        if let Err(error) = result {
            let _ = output.send(AgentEvent::Failed(error.to_string())).await;
        }
    });
    Ok(AgentSession { commands, events })
}

async fn shutdown(wire: Wire, mut child: Child) {
    drop(wire);
    if timeout(CLOSE_LIMIT, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

struct Permission {
    rpc_id: Value,
    options: Vec<String>,
}

#[derive(Default)]
struct Turn {
    request: Option<u64>,
    cancelled: Option<Instant>,
    permissions: HashMap<u64, Permission>,
}

impl Turn {
    async fn deny_pending(&mut self, wire: &mut Wire) -> Result<(), AcpError> {
        for (_, request) in self.permissions.drain() {
            wire.permission(request.rpc_id, None).await?;
        }
        Ok(())
    }
}

async fn interact(
    wire: &mut Wire,
    session: &str,
    mut commands: mpsc::Receiver<AgentCommand>,
    events: &mpsc::Sender<AgentEvent>,
) -> Result<(), AcpError> {
    let mut turn = Turn::default();
    let mut permission_serial = 0;
    let mut pending_event = None;
    loop {
        let event = tokio::select! {
            cmd = commands.recv() => match cmd {
                Some(AgentCommand::Prompt(text)) if turn.request.is_none() => {
                    turn.request = Some(wire.request("session/prompt", json!({
                        "sessionId": session, "prompt": [{"type": "text", "text": text}]
                    })).await?);
                    None
                }
                Some(AgentCommand::Prompt(_)) => None,
                Some(AgentCommand::Cancel) if turn.request.is_some() && turn.cancelled.is_none() => {
                    pending_event = None;
                    let deadline = Instant::now() + CANCEL_LIMIT;
                    turn.cancelled = Some(deadline);
                    timeout_at(deadline, async {
                        turn.deny_pending(wire).await?;
                        wire.send(json!({
                            "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}
                        })).await
                    }).await.map_err(|_| AcpError::Timeout("cancelamento"))??;
                    None
                }
                Some(AgentCommand::Cancel) => None,
                Some(AgentCommand::Permission { request_id, option_id }) => {
                    let recognized = turn.permissions.get(&request_id).is_some_and(|request| {
                        option_id.as_ref().is_none_or(|id| request.options.contains(id))
                    });
                    if recognized && let Some(request) = turn.permissions.remove(&request_id) {
                        wire.permission(request.rpc_id, option_id).await?;
                    }
                    None
                }
                None | Some(AgentCommand::Close) => {
                    turn.deny_pending(wire).await?;
                    return Ok(());
                }
            },
            _ = events.closed() => return Ok(()),
            _ = async { sleep_until(turn.cancelled.expect("cancelamento armado")).await },
                if turn.cancelled.is_some() => return Err(AcpError::Timeout("cancelamento")),
            permit = events.reserve(), if pending_event.is_some() => {
                let Ok(permit) = permit else { return Ok(()) };
                permit.send(pending_event.take().expect("evento aguardando entrega"));
                None
            },
            msg = wire.read(), if pending_event.is_none() => {
                handle(wire, msg?, session, &mut turn, &mut permission_serial).await?
            },
        };
        if event.is_some() {
            pending_event = event;
        }
    }
}

async fn handle(
    wire: &mut Wire,
    msg: Value,
    session: &str,
    turn: &mut Turn,
    permission_serial: &mut u64,
) -> Result<Option<AgentEvent>, AcpError> {
    let params = &msg["params"];
    let active =
        params["sessionId"] == session && turn.request.is_some() && turn.cancelled.is_none();
    let event = match (msg["method"].as_str(), msg.get("id")) {
        (Some("session/update"), None) if params["update"]["sessionUpdate"] == "notice" => {
            parse_notice(params)
                .filter(|(id, _)| *id == session)
                .map(|(_, event)| event)
        }
        (Some("session/update"), None) if active => update(&params["update"]),
        (Some("session/request_permission"), Some(id)) if active => {
            let (title, has_details) = permission_description(&params["toolCall"]);
            let options = params["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|opt| {
                    let kind = opt["kind"].as_str()?;
                    let reject = match kind {
                        "reject_once" => true,
                        "allow_once" if has_details => false,
                        _ => return None,
                    };
                    let id = opt["optionId"].as_str()?.to_owned();
                    let label = format!("{} ({kind})", opt["name"].as_str()?);
                    Some(PermissionOption { id, label, reject })
                })
                .collect::<Vec<_>>();
            if options.is_empty() {
                wire.permission(id.clone(), None).await?;
                return Ok(None);
            }
            *permission_serial += 1;
            let request_id = *permission_serial;
            turn.permissions.insert(
                request_id,
                Permission {
                    rpc_id: id.clone(),
                    options: options.iter().map(|option| option.id.clone()).collect(),
                },
            );
            Some(AgentEvent::Permission {
                request_id,
                title,
                options,
            })
        }
        (Some(method), Some(id)) => {
            wire.unavailable(method, id.clone()).await?;
            None
        }
        (None, Some(id)) if id.as_u64().is_some_and(|id| Some(id) == turn.request) => {
            let cancelled = turn.cancelled.take().is_some();
            turn.deny_pending(wire).await?;
            turn.request = None;
            let reason = match reply(&msg) {
                Ok(result) => result["stopReason"]
                    .as_str()
                    .unwrap_or("end_turn")
                    .to_owned(),
                Err(AcpError::Remote(-32800)) if cancelled => "cancelled".into(),
                Err(error) => return Ok(Some(AgentEvent::Failed(error.to_string()))),
            };
            Some(AgentEvent::Finished(reason))
        }
        _ => None,
    };
    Ok(event)
}

fn permission_description(call: &Value) -> (String, bool) {
    let mut description = call["title"]
        .as_str()
        .unwrap_or("Operação do agente")
        .to_owned();
    let kind = call["kind"].as_str();
    if let Some(kind) = kind {
        description.push_str(&format!("\nTipo: {kind}"));
    }
    let mut has_details = false;
    for (key, label) in [
        ("locations", "Locais"),
        ("rawInput", "Argumentos"),
        ("content", "Conteúdo"),
    ] {
        let value = &call[key];
        if value.is_null()
            || value.as_array().is_some_and(Vec::is_empty)
            || value.as_object().is_some_and(serde_json::Map::is_empty)
            || value.as_str().is_some_and(|value| value.trim().is_empty())
        {
            continue;
        }
        if let Ok(formatted) = serde_json::to_string_pretty(value) {
            has_details |= key != "locations" || matches!(kind, Some("read" | "search"));
            description.push_str(&format!("\n{label}:\n{formatted}"));
        }
    }
    if !has_details {
        description.push_str("\nO agente não enviou detalhes suficientes para aprovar.");
    }
    (description, has_details)
}

fn parse_notice(params: &Value) -> Option<(&str, AgentEvent)> {
    let update = &params["update"];
    if update["sessionUpdate"] != "notice" {
        return None;
    }
    let session = params["sessionId"].as_str()?;
    let title = update["title"].as_str().filter(|title| !title.is_empty())?;
    let text = match update["description"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        Some(description) => format!("{title} — {description}"),
        None => title.to_owned(),
    };
    Some((session, AgentEvent::Notice(text)))
}

fn update(update: &Value) -> Option<AgentEvent> {
    let text = || {
        let content = &update["content"];
        (content["type"] == "text")
            .then(|| content["text"].as_str())
            .flatten()
            .map(str::to_owned)
    };
    match update["sessionUpdate"].as_str()? {
        "agent_message_chunk" => text().map(AgentEvent::Text),
        "agent_thought_chunk" => text().map(AgentEvent::Thought),
        "tool_call" | "tool_call_update" => Some(AgentEvent::Tool {
            id: update["toolCallId"].as_str()?.into(),
            title: update["title"].as_str().map(str::to_owned),
            status: update["status"].as_str().map(str::to_owned),
        }),
        _ => None,
    }
}
