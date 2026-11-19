use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use tupi_app::App;
use tupi_domain::Event;
use tupi_kernel::{
    ChatRequest, Command, CommandError, CommandHandler, CommandOutcome, EventBus, Provider,
    ProviderError, ProviderEvent, ProviderRegistry, ProviderStream,
};

struct EchoModelProvider;

struct LocalModelProvider;

#[async_trait]
impl Provider for LocalModelProvider {
    fn id(&self) -> &str {
        "local"
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec!["lfm3-q8".into()])
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        EchoModelProvider.stream_chat(request).await
    }
}

#[async_trait]
impl Provider for EchoModelProvider {
    fn id(&self) -> &str {
        "echo"
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(Vec::new())
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        let items = vec![Ok(ProviderEvent::Text(request.model))];
        Ok(Box::pin(futures_util::stream::iter(items)))
    }
}

#[async_trait]
impl Provider for SlowProvider {
    fn id(&self) -> &str {
        "slow"
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(Vec::new())
    }

    async fn stream_chat(&self, _request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        let first = futures_util::stream::iter(vec![Ok(ProviderEvent::Text("a".to_string()))]);
        Ok(Box::pin(first.chain(futures_util::stream::pending::<
            Result<ProviderEvent, ProviderError>,
        >())))
    }
}

struct SlowProvider;

fn registry(provider: Arc<dyn Provider>) -> ProviderRegistry {
    let registry = ProviderRegistry::new();
    registry.register(provider);
    registry
}

#[tokio::test]
async fn set_model_rejects_removed_local_quant() {
    let app = App::new(
        registry(Arc::new(LocalModelProvider)),
        "local",
        "lfm3-q8".into(),
        EventBus::new(16),
    );
    for model in ["local/lfm3-bf16", "lfm2.5-mini-bf16"] {
        assert!(
            app.handle(Command::SetModel { model: model.into() })
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn set_model_changes_model_for_next_request() {
    let bus = EventBus::new(16);
    let mut rx = bus.subscribe();
    let app = App::new(
        registry(Arc::new(EchoModelProvider)),
        "echo",
        "deepseek-flash".into(),
        bus,
    );

    let outcome = app
        .handle(Command::SetModel {
            model: "deepseek-v4-pro".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        outcome,
        CommandOutcome::ModelChanged {
            model: "deepseek-v4-pro".into()
        }
    );

    let CommandOutcome::Started { request_id } = app
        .handle(Command::SendMessage { text: "oi".into() })
        .await
        .unwrap()
    else {
        panic!("esperava Started");
    };

    // Trocar de modelo recalcula a janela de contexto e publica o teto
    // antes de qualquer turno.
    match rx.recv().await.unwrap() {
        Event::ContextBudget { .. } => {}
        other => panic!("esperava ContextBudget, veio {other:?}"),
    }

    assert_eq!(
        rx.recv().await.unwrap(),
        Event::Token {
            request_id,
            text: "deepseek-v4-pro".into()
        }
    );
}

#[tokio::test]
async fn set_model_while_streaming_is_busy() {
    let app = App::new(
        registry(Arc::new(SlowProvider)),
        "slow",
        "modelo".into(),
        EventBus::new(16),
    );

    app.handle(Command::SendMessage { text: "oi".into() })
        .await
        .unwrap();

    let outcome = app
        .handle(Command::SetModel {
            model: "outro".into(),
        })
        .await;

    assert!(matches!(outcome, Err(CommandError::Busy)));
}

#[tokio::test]
async fn set_model_persists_provider_and_model_in_store() {
    let path = std::env::temp_dir().join(format!("tupi-set-model-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Arc::new(tupi_store::Store::open(&path).unwrap());

    let bus = EventBus::new(16);
    let app = App::with_store(
        registry(Arc::new(EchoModelProvider)),
        "echo",
        "deepseek-flash".into(),
        bus,
        Some(Arc::clone(&store)),
    );

    app.handle(Command::SetModel {
        model: "echo/gemini-4-hydrogen-high".into(),
    })
    .await
    .unwrap();

    drop(app);
    drop(store);

    let reopened = tupi_store::Store::open(&path).unwrap();
    assert_eq!(
        App::load_selected_model(&reopened),
        Some(("echo".to_string(), "gemini-4-hydrogen-high".to_string()))
    );
    let _ = std::fs::remove_file(&path);
}
