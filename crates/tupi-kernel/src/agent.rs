use tokio::sync::mpsc;

pub struct AgentSession {
    pub commands: mpsc::Sender<AgentCommand>,
    pub events: mpsc::Receiver<AgentEvent>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AgentCommand {
    Prompt(String),
    Cancel,
    Permission {
        request_id: u64,
        option_id: Option<String>,
    },
    Close,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    pub label: String,
    pub reject: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AgentEvent {
    Text(String),
    Thought(String),
    Tool {
        id: String,
        title: Option<String>,
        status: Option<String>,
    },
    Permission {
        request_id: u64,
        title: String,
        options: Vec<PermissionOption>,
    },
    Finished(String),
    Notice(String),
    Failed(String),
}
