//! A TUI conversa com uma sessão de agente, não com um provider de chat.

use std::{collections::VecDeque, future::pending, sync::Arc, time::Duration};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use futures_util::StreamExt;
use ratatui::{
    layout::Rect,
    widgets::{Block, Clear, Paragraph, Wrap},
};
use tokio::task::JoinHandle;
use tupi_kernel::agent::{AgentCommand, AgentEvent, AgentSession, PermissionOption};

use crate::{
    run::{draw, scroll_down, scroll_up},
    state::{ChatEntry, ChatState, Status},
    terminal::TerminalGuard,
};

#[async_trait::async_trait]
pub trait AgentBackend: Send + Sync {
    fn available(&self) -> Vec<String>;
    async fn open(&self, id: &str, remember: bool) -> Result<AgentSession, String>;
}

pub fn parse_acp_command(input: &str) -> Option<Result<Option<&str>, &'static str>> {
    let mut words = input.split_whitespace();
    if words.next()? != "/acp" {
        return None;
    }
    let id = words.next();
    if words.next().is_some() {
        return Some(Err("uso: /acp <agente>"));
    }
    Some(Ok(id))
}

fn refresh_completion(chat: &mut ChatState, available: &[String]) {
    let input = chat.input.trim_start();
    let suggestions: Vec<String> = if let Some(prefix) = input.strip_prefix("/acp ") {
        available
            .iter()
            .filter(|id| id.starts_with(prefix))
            .map(|id| format!("/acp {id}"))
            .filter(|item| item != input)
            .collect()
    } else if !input.is_empty() && "/acp".starts_with(input) && input != "/acp" {
        vec!["/acp ".into()]
    } else {
        Vec::new()
    };
    if chat.suggestion_index >= suggestions.len() {
        chat.suggestion_index = 0;
    }
    chat.suggestions = (!suggestions.is_empty()).then_some(suggestions);
}

struct Permission {
    id: u64,
    title: String,
    options: Vec<PermissionOption>,
    selection: Option<usize>,
}

#[derive(Default)]
struct Ui {
    chat: ChatState,
    active: Option<(String, AgentSession)>,
    opening: Option<JoinHandle<Opened>>,
    permissions: VecDeque<Permission>,
}

type Opened = (String, Result<AgentSession, String>);

impl Ui {
    fn active_id(&self) -> Option<&str> {
        self.active.as_ref().map(|(id, _)| id.as_str())
    }

    fn can_open(&self) -> bool {
        self.opening.is_none() && self.chat.status == Status::Idle && self.permissions.is_empty()
    }

    fn begin_open(&mut self, backend: Arc<dyn AgentBackend>, id: String, remember: bool) {
        if !self.can_open() {
            self.chat.notice = Some("Aguarde o fim do turno para trocar o ACP.".into());
            return;
        }
        self.chat.notice = Some(format!("Abrindo ACP: {id}…"));
        self.opening = Some(tokio::spawn(async move {
            let result = backend.open(&id, remember).await;
            (id, result)
        }));
    }

    fn finish_open(&mut self, id: String, result: Result<AgentSession, String>) {
        match result {
            Ok(agent) => {
                if let Some((_, old)) = self.active.replace((id.clone(), agent)) {
                    let _ = old.commands.try_send(AgentCommand::Close);
                }
                self.chat = ChatState::default();
                self.chat.acp_mode = true;
                self.chat.notice = Some(format!("ACP ativo: {id}"));
                self.permissions.clear();
            }
            Err(error) => self.chat.notice = Some(format!("ACP {id}: {error}")),
        }
    }

    fn send(&mut self, command: AgentCommand) -> bool {
        match self.active.as_ref() {
            Some((_, agent)) => match agent.commands.try_send(command) {
                Ok(()) => true,
                Err(_) => {
                    self.chat.notice = Some("Não foi possível enviar ao ACP.".into());
                    false
                }
            },
            None => false,
        }
    }

    fn prompt(&mut self, text: String) -> bool {
        if !self.can_open() {
            self.chat.notice = Some("Aguarde a sessão ficar livre.".into());
            return false;
        }
        if self.active.is_none() {
            self.chat.notice = Some("Nenhum ACP selecionado. Use /acp para escolher.".into());
            return false;
        }
        if !self.send(AgentCommand::Prompt(text.clone())) {
            return false;
        }
        self.chat.push_user(&text);
        self.chat.begin_assistant();
        self.chat.scroll = 0;
        true
    }

    fn event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Text(text) => self.chat.append_token(&display_text(&text)),
            AgentEvent::Thought(_) => {}
            AgentEvent::Tool { id, title, status } => {
                if !self
                    .chat
                    .lines
                    .iter()
                    .rev()
                    .any(|entry| matches!(entry, ChatEntry::Tool { call_id, .. } if call_id == &id))
                {
                    let label = title
                        .as_deref()
                        .map(display_text)
                        .unwrap_or_else(|| "Ferramenta".into());
                    self.chat.push_tool_started(&id, "ACP", &label, "");
                }
                match status.as_deref() {
                    Some("completed") => self.chat.finish_tool(&id, true, None, None),
                    Some("failed" | "cancelled") => self.chat.finish_tool(&id, false, None, None),
                    _ => {}
                }
            }
            AgentEvent::Permission {
                request_id,
                title,
                options,
            } => {
                if options.is_empty() {
                    self.send(AgentCommand::Permission {
                        request_id,
                        option_id: None,
                    });
                } else {
                    self.permissions.push_back(Permission {
                        id: request_id,
                        title: display_text(&title),
                        options,
                        selection: None,
                    });
                }
            }
            AgentEvent::Finished(reason) => {
                self.clear_turn();
                if reason == "cancelled" {
                    self.chat.notice = Some("Turno ACP cancelado.".into());
                } else if reason != "end_turn" {
                    self.chat.notice =
                        Some(format!("Turno ACP encerrado: {}", display_text(&reason)));
                }
            }
            AgentEvent::Notice(message) => self.chat.notice = Some(display_text(&message)),
            AgentEvent::Failed(message) => {
                self.clear_turn();
                self.chat.fail(&display_text(&message));
            }
        }
    }

    fn clear_turn(&mut self) {
        self.chat.finish_assistant();
        self.permissions.clear();
        for entry in &mut self.chat.lines {
            if let ChatEntry::Tool { ok, .. } = entry
                && ok.is_none()
            {
                *ok = Some(false);
            }
        }
    }

    fn disconnected(&mut self) {
        self.active = None;
        self.clear_turn();
        if self.chat.notice.is_none() {
            self.chat.notice =
                Some("A sessão ACP foi encerrada. Use /acp para abrir outra.".into());
        }
    }

    fn submit(&mut self, backend: &Arc<dyn AgentBackend>) {
        let input = self.chat.input.trim().to_owned();
        if input.is_empty() {
            return;
        }
        match parse_acp_command(&input) {
            Some(Ok(Some(id))) => {
                if backend.available().iter().any(|available| available == id) {
                    self.begin_open(Arc::clone(backend), id.to_owned(), true);
                } else {
                    self.chat.notice = Some(format!(
                        "ACP {id} indisponível. {}",
                        catalog_notice(&backend.available())
                    ));
                }
            }
            Some(Ok(None)) => self.chat.notice = Some(catalog_notice(&backend.available())),
            Some(Err(usage)) => self.chat.notice = Some(usage.into()),
            None if is_legacy_command(&input) => {
                self.chat.notice = Some("Comando do modo legado indisponível em ACP.".into());
            }
            None => {
                if !self.prompt(input) {
                    return;
                }
            }
        }
        self.chat.input.clear();
        self.chat.suggestions = None;
        self.chat.suggestion_index = 0;
    }

    fn permission_key(&mut self, key: KeyCode) {
        let Some(permission) = self.permissions.front_mut() else {
            return;
        };
        let selection = match key {
            KeyCode::Down => {
                permission.selection = Some(
                    permission
                        .selection
                        .map_or(0, |index| (index + 1) % permission.options.len()),
                );
                return;
            }
            KeyCode::Up => {
                let len = permission.options.len();
                permission.selection = Some(
                    permission
                        .selection
                        .map_or(len - 1, |index| (index + len - 1) % len),
                );
                return;
            }
            KeyCode::Enter => match permission.selection {
                Some(index) => permission
                    .options
                    .get(index)
                    .map(|option| option.id.clone()),
                None => return,
            },
            KeyCode::Esc => permission
                .options
                .iter()
                .find(|option| option.reject)
                .map(|option| option.id.clone()),
            _ => return,
        };
        let request_id = permission.id;
        if self.send(AgentCommand::Permission {
            request_id,
            option_id: selection,
        }) {
            self.permissions.pop_front();
        }
    }
}

fn display_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn is_legacy_command(input: &str) -> bool {
    let word = input.split_whitespace().next().unwrap_or("");
    matches!(
        word,
        "/connect" | "/models" | "/sessions" | "/dashboard" | "/sdd" | "/effort"
    ) || word.starts_with("/workflows/")
}

fn catalog_notice(available: &[String]) -> String {
    if available.is_empty() {
        "Nenhum ACP encontrado no PATH. Para começar, instale Codex ACP ou OpenCode.\nCodex: npm install -g @agentclientprotocol/codex-acp · OpenCode: opencode.ai/download".into()
    } else {
        format!(
            "ACPs detectados: {}. Digite /acp e use o autocomplete.",
            available.join(", ")
        )
    }
}

async fn next_agent(active: &mut Option<(String, AgentSession)>) -> Option<AgentEvent> {
    match active {
        Some((_, session)) => session.events.recv().await,
        None => pending().await,
    }
}

async fn next_open(opening: &mut Option<JoinHandle<Opened>>) -> Opened {
    match opening {
        Some(open) => open
            .await
            .unwrap_or_else(|_| ("agente".into(), Err("falha interna na abertura".into()))),
        None => pending().await,
    }
}

pub async fn run(
    backend: Arc<dyn AgentBackend>,
    initial: Option<String>,
    mut notices: Vec<String>,
) -> anyhow::Result<()> {
    let mut terminal = TerminalGuard::enter()?;
    let mut keys = EventStream::new();
    let mut ui = Ui::default();
    ui.chat.acp_mode = true;
    match initial {
        Some(id) => ui.begin_open(Arc::clone(&backend), id, false),
        None => {
            notices.insert(
                0,
                format!(
                    "Nenhum ACP pré-configurado.\n{}",
                    catalog_notice(&backend.available())
                ),
            );
            ui.chat.notice = Some(notices.join("\n"));
        }
    }
    loop {
        terminal.draw(|frame| {
            draw(frame, &ui.chat, ui.active_id().unwrap_or(""), "");
            if let Some(permission) = ui.permissions.front() {
                draw_permission(frame, permission);
            }
        })?;
        tokio::select! {
            key = keys.next() => match key.transpose()? {
                Some(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    if !handle_key(&mut ui, &backend, key) { break; }
                }
                Some(Event::Paste(text)) if ui.permissions.is_empty() => {
                    ui.chat.input.push_str(&crate::clipboard::normalize_paste(&text));
                    refresh_input(&mut ui.chat, &backend);
                }
                Some(Event::Mouse(event)) if ui.permissions.is_empty() => match event.kind {
                    MouseEventKind::ScrollUp => scroll_up(&mut ui.chat, 3),
                    MouseEventKind::ScrollDown => scroll_down(&mut ui.chat, 3),
                    _ => {}
                }
                Some(_) => {}
                None => break,
            },
            opened = next_open(&mut ui.opening) => {
                ui.opening = None;
                ui.finish_open(opened.0, opened.1);
                if !notices.is_empty() && ui.active.is_some() {
                    let status = ui.chat.notice.take().unwrap_or_default();
                    let warnings = std::mem::take(&mut notices);
                    ui.chat.notice = Some(format!("{status}\n{}", warnings.join("\n")));
                }
            },
            event = next_agent(&mut ui.active) => match event {
                Some(event) => ui.event(event),
                None => ui.disconnected(),
            },
            () = tokio::time::sleep(Duration::from_millis(100)), if ui.chat.status == Status::Streaming => {},
        }
    }
    if let Some(opening) = ui.opening.take() {
        opening.abort();
    }
    ui.send(AgentCommand::Close);
    Ok(())
}

fn refresh_input(chat: &mut ChatState, backend: &Arc<dyn AgentBackend>) {
    let available = if chat.input.trim_start().starts_with("/acp ") {
        backend.available()
    } else {
        Vec::new()
    };
    refresh_completion(chat, &available);
}

fn handle_key(ui: &mut Ui, backend: &Arc<dyn AgentBackend>, key: KeyEvent) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return false;
    }
    if !ui.permissions.is_empty() {
        ui.permission_key(key.code);
        return true;
    }
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) if ui.chat.status == Status::Streaming => {
            ui.send(AgentCommand::Cancel);
        }
        (KeyCode::Esc, _) if ui.opening.is_some() => {
            if let Some(opening) = ui.opening.take() {
                opening.abort();
            }
            ui.chat.notice = Some("Abertura de ACP cancelada.".into());
        }
        (KeyCode::Esc, _) => {
            ui.chat.suggestions = None;
        }
        (KeyCode::Tab, _) if ui.chat.suggestions_visible() => {
            if let Some(choice) = ui.chat.suggestion_selected().map(str::to_owned) {
                ui.chat.input = choice;
                refresh_input(&mut ui.chat, backend);
            }
        }
        (KeyCode::Up, _) if ui.chat.suggestions_visible() => ui.chat.suggestion_prev(),
        (KeyCode::Down, _) if ui.chat.suggestions_visible() => ui.chat.suggestion_next(),
        (KeyCode::PageUp, _) => scroll_up(&mut ui.chat, 10),
        (KeyCode::PageDown, _) => scroll_down(&mut ui.chat, 10),
        (KeyCode::Enter, modifiers) if modifiers.contains(KeyModifiers::SHIFT) => {
            ui.chat.input.push('\n');
            refresh_input(&mut ui.chat, backend);
        }
        (KeyCode::Enter, _) => ui.submit(backend),
        (KeyCode::Backspace, _) => {
            ui.chat.input.pop();
            refresh_input(&mut ui.chat, backend);
        }
        (KeyCode::Char('v'), modifiers) if modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(text) = crate::clipboard::paste_from_system() {
                ui.chat
                    .input
                    .push_str(&crate::clipboard::normalize_paste(&text));
                refresh_input(&mut ui.chat, backend);
            }
        }
        (KeyCode::Char(character), modifiers)
            if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            ui.chat.input.push(character);
            refresh_input(&mut ui.chat, backend);
        }
        _ => {}
    }
    true
}

fn draw_permission(frame: &mut ratatui::Frame<'_>, permission: &Permission) {
    let area = frame.area();
    let width = area.width.min(90);
    let height = area.height.min(16);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let mut choices = String::from("↑/↓ selecionam · Enter confirma · Esc recusa\n");
    for (index, option) in permission.options.iter().enumerate() {
        let marker = if permission.selection == Some(index) {
            "›"
        } else {
            " "
        };
        let label = display_text(&option.label).replace('\n', " ");
        choices.push_str(&format!("{marker} {label}\n"));
    }
    choices.push('\n');
    choices.push_str(&permission.title);
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(choices)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Permissão solicitada pelo agente ACP ")),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_completion_matches_available_ids() {
        let mut chat = ChatState::default();
        chat.input = "/acp o".into();
        refresh_completion(&mut chat, &["codex".into(), "opencode".into()]);
        assert_eq!(
            chat.suggestions.as_deref(),
            Some(&["/acp opencode".into()][..])
        );
        refresh_completion(&mut chat, &[]);
        assert!(chat.suggestions.is_none());
        assert_eq!(
            parse_acp_command("/acp opencode"),
            Some(Ok(Some("opencode")))
        );
        assert_eq!(parse_acp_command("/acp"), Some(Ok(None)));
        assert_eq!(parse_acp_command("/acp-other"), None);
    }

    #[tokio::test]
    async fn acp_switch_restarts_conversation() {
        let mut ui = Ui::default();
        let (first, mut previous) = session();
        ui.finish_open("codex".into(), Ok(first));
        assert!(ui.prompt("antigo".into()));
        assert_eq!(
            previous.recv().await,
            Some(AgentCommand::Prompt("antigo".into()))
        );
        assert!(!ui.can_open());
        ui.event(AgentEvent::Finished("end_turn".into()));
        ui.finish_open("opencode".into(), Err("falha de abertura".into()));
        assert_eq!(ui.active_id(), Some("codex"));
        assert!(ui.chat.lines.iter().any(|entry| matches!(entry,
            ChatEntry::Message { content, .. } if content == "antigo")));

        let (second, mut wire) = session();
        ui.finish_open("opencode".into(), Ok(second));
        assert_eq!(ui.active_id(), Some("opencode"));
        assert!(!ui.chat.lines.iter().any(|entry| matches!(entry,
            ChatEntry::Message { content, .. } if content == "antigo")));
        assert!(ui.prompt("novo".into()));
        assert_eq!(wire.recv().await, Some(AgentCommand::Prompt("novo".into())));
    }

    #[tokio::test]
    async fn mcp_failure_warning_is_nonfatal_and_never_reports_unconfirmed_connection() {
        let mut ui = Ui::default();
        let (agent, mut wire) = session();
        ui.finish_open("opencode".into(), Ok(agent));
        assert_eq!(ui.active_id(), Some("opencode"));
        assert!(
            !ui.chat
                .notice
                .as_deref()
                .unwrap_or("")
                .contains("MCP conectado")
        );
        ui.event(AgentEvent::Notice("tupi-docs indisponível".into()));
        assert_eq!(ui.chat.notice.as_deref(), Some("tupi-docs indisponível"));
        assert!(ui.prompt("continuar".into()));
        assert_eq!(
            wire.recv().await,
            Some(AgentCommand::Prompt("continuar".into()))
        );
    }

    fn session() -> (AgentSession, tokio::sync::mpsc::Receiver<AgentCommand>) {
        let (commands, wire) = tokio::sync::mpsc::channel(2);
        let (_, events) = tokio::sync::mpsc::channel(2);
        (AgentSession { commands, events }, wire)
    }
}
