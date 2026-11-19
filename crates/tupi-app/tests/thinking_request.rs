use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use tupi_app::app::App;
use tupi_domain::{Event, ThinkingMode, ToolCall};
use tupi_kernel::{
    ChatRequest, Command, CommandHandler, CommandOutcome, EventBus, Provider, ProviderError,
    ProviderEvent, ProviderRegistry, ProviderStream, Tool, ToolError, ToolRegistry, ToolSpec,
};

/// Provedor que guarda cada `ChatRequest` e responde por roteiro: o primeiro
/// passo pede a tool `troca`, que muda o esforço no meio do turno; os demais
/// respondem em texto.
struct Capture {
    seen: Mutex<Vec<ChatRequest>>,
}

#[async_trait]
impl Provider for Capture {
    fn id(&self) -> &str {
        "fake"
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec!["modelo".to_string()])
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        let step = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(request);
            seen.len()
        };
        let events = if step == 1 {
            vec![Ok(ProviderEvent::ToolCalls(vec![ToolCall {
                id: "call-1".to_string(),
                name: "troca".to_string(),
                arguments: "{}".to_string(),
            }]))]
        } else {
            vec![Ok(ProviderEvent::Text("ok".to_string()))]
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

/// Tool que troca o esforço pelo mesmo caminho do comando (`/effort high`).
struct SwitchTool {
    app: Arc<Mutex<Option<Arc<App>>>>,
    switched: Arc<AtomicBool>,
}

impl Tool for SwitchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "troca".to_string(),
            description: "troca o esforço da sessão".to_string(),
            schema: serde_json::json!({"type": "object"}),
        }
    }

    fn effect(&self, _: &serde_json::Value) -> tupi_kernel::Effect {
        tupi_kernel::Effect::ReadOnly
    }

    fn call(&self, _arguments: serde_json::Value) -> Result<String, ToolError> {
        let app = self
            .app
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| ToolError::Other("app não ligado à tool".to_string()))?;
        let handle = tokio::runtime::Handle::current();
        handle
            .block_on(app.handle(Command::SetThinking {
                mode: ThinkingMode::High,
            }))
            .map_err(|error| ToolError::Other(error.to_string()))?;
        self.switched.store(true, Ordering::SeqCst);
        Ok("esforço trocado".to_string())
    }
}

async fn run_turn(app: &Arc<App>, receiver: &mut tokio::sync::broadcast::Receiver<Event>) {
    let CommandOutcome::Started { .. } = app
        .handle(Command::SendMessage {
            text: "oi".to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("esperava Started");
    };

    loop {
        match receiver.recv().await.unwrap() {
            Event::StreamFinished { .. } => return,
            Event::StreamFailed { message, .. } => panic!("stream falhou: {message}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn the_effort_of_the_session_reaches_the_next_step_request() {
    let capture = Arc::new(Capture {
        seen: Mutex::new(Vec::new()),
    });
    let providers = ProviderRegistry::new();
    providers.register(capture.clone());

    let slot = Arc::new(Mutex::new(None));
    let switched = Arc::new(AtomicBool::new(false));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(SwitchTool {
        app: Arc::clone(&slot),
        switched: Arc::clone(&switched),
    }));

    let events = EventBus::new(64);
    let mut receiver = events.subscribe();
    let app = App::with_tools(
        providers,
        "fake",
        "modelo".to_string(),
        events,
        None,
        tools,
        String::new(),
    )
    .with_thinking(ThinkingMode::Low);
    *slot.lock().unwrap() = Some(Arc::clone(&app));

    run_turn(&app, &mut receiver).await;
    assert!(
        switched.load(Ordering::SeqCst),
        "a tool deveria ter trocado o esforço no meio do turno"
    );

    let seen = capture.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "o turno deveria ter dois passos");
    assert_eq!(
        seen[0].thinking,
        Some(ThinkingMode::Low),
        "o passo em andamento mantém o nível com que começou"
    );
    assert_eq!(
        seen[1].thinking,
        Some(ThinkingMode::High),
        "o passo seguinte lê o nível novo"
    );
}

#[tokio::test]
async fn auto_leaves_the_request_without_a_level() {
    let capture = Arc::new(Capture {
        seen: Mutex::new(Vec::new()),
    });
    let providers = ProviderRegistry::new();
    providers.register(capture.clone());

    let events = EventBus::new(64);
    let mut receiver = events.subscribe();
    let app = App::with_tools(
        providers,
        "fake",
        "modelo".to_string(),
        events,
        None,
        ToolRegistry::new(),
        String::new(),
    );

    run_turn(&app, &mut receiver).await;

    let seen = capture.seen.lock().unwrap();
    assert!(!seen.is_empty(), "o provider deveria ter recebido o request");
    assert_eq!(
        seen[0].thinking, None,
        "`auto` não inventa campo: omite o nível no request"
    );
}
