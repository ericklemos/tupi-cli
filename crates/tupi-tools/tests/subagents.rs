use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU8, Ordering};

use serde_json::{Value, json};
use tupi_kernel::generate::{GenerateError, Generator, GeneratorSlot};
use tupi_kernel::{
    AgentMode, ChatRequest, Effect, Provider, ProviderError, ProviderEvent, ProviderRegistry,
    ProviderStream, Tool, ToolError, ToolRegistry, ToolSpec,
};
use tupi_tools::subagents::{Agent, AgentBackend, AgentConfig, DelegateTool, coordinator_tools};

struct Local;

impl Generator for Local {
    fn model_id(&self) -> &str {
        "test-local"
    }

    fn generate(&self, prompt: &str, _: usize) -> Result<String, GenerateError> {
        if prompt.contains("documento.md:2:") {
            Ok("Achado: documento.md:2".into())
        } else {
            Ok("novo".into())
        }
    }
}

struct TruncatedLocal;

impl Generator for TruncatedLocal {
    fn model_id(&self) -> &str {
        "test-local"
    }

    fn generate(&self, _: &str, max_tokens: usize) -> Result<String, GenerateError> {
        Err(GenerateError::Truncated {
            reason: "length".into(),
            max_tokens,
            text: "Achado: documento.md:1".into(),
        })
    }
}

#[test]
fn truncated_local_output_is_explore_only() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("documento.md");
    fs::write(&file, "texto antigo\n").unwrap();
    let mode = Arc::new(AtomicU8::new(AgentMode::Execution.as_u8()));
    let slot = Arc::new(GeneratorSlot::new(Arc::new(TruncatedLocal)));
    let delegate = build(root.path(), mode, slot);

    let result = delegate.call(json!({
        "agent": "explore", "brief": "Localize", "path": "documento.md"
    })).unwrap();
    assert!(result.contains("Resultado parcial") && result.contains("documento.md:1"), "{result}");

    let error = delegate.call(json!({
        "agent": "writer", "brief": "Substitua", "path": "documento.md",
        "apply": true, "old": "antigo"
    })).unwrap_err();
    assert!(error.to_string().contains("length"));
    assert_eq!(fs::read_to_string(file).unwrap(), "texto antigo\n");
}

enum Reply {
    Text,
    PartialError,
    PartialEof,
    Incomplete,
    Pending,
}

struct Remote {
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    reply: Reply,
}

#[async_trait::async_trait]
impl Provider for Remote {
    fn id(&self) -> &str {
        "test-api"
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        panic!("a delegação usa o ID configurado, não o catálogo")
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let stream: ProviderStream = match self.reply {
            Reply::Text => Box::pin(futures_util::stream::iter([
                Ok(ProviderEvent::Text("achado".into())),
                Ok(ProviderEvent::Finished("stop".into())),
            ])),
            Reply::PartialError => Box::pin(futures_util::stream::iter([
                Ok(ProviderEvent::Text("novo".into())),
                Err(ProviderError::Network("falha de teste".into())),
            ])),
            Reply::PartialEof => Box::pin(futures_util::stream::iter([
                Ok(ProviderEvent::Text("novo".into())),
            ])),
            Reply::Incomplete => Box::pin(futures_util::stream::iter([
                Ok(ProviderEvent::Text("novo".into())),
                Ok(ProviderEvent::Finished("incomplete".into())),
            ])),
            Reply::Pending => Box::pin(futures_util::stream::pending()),
        };
        Ok(stream)
    }
}

fn remote_delegate(
    root: &Path,
    runtime: &tokio::runtime::Runtime,
    registry: ProviderRegistry,
) -> DelegateTool {
    let remote = || AgentBackend::Remote {
        registry: registry.clone(),
        provider: "test-api".into(),
        model: "anthropic/modelo".into(),
        runtime: runtime.handle().clone(),
    };
    DelegateTool::with_backends(
        root.into(),
        Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root, Agent::Explore), remote()),
        (AgentConfig::load(root, Agent::Writer), remote()),
    )
}

#[test]
fn remote_delegate_uses_configured_model_without_tools() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("documento.md"), "texto antigo\n").unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
    let registry = ProviderRegistry::new();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let delegate = remote_delegate(root.path(), &runtime, registry.clone());
    let req = json!({"agent":"explore","brief":"Localize","terms":["antigo"]});
    assert_eq!(delegate.effect(&req), Effect::Opaque);
    assert!(delegate.call(req.clone()).unwrap_err().to_string().contains("test-api"));
    let no_evidence = json!({"agent":"explore","brief":"Localize","terms":["inexistente"]});
    assert!(delegate.call(no_evidence).unwrap_err().to_string().contains("test-api"));
    registry.register(Arc::new(Remote { requests: requests.clone(), reply: Reply::Text }));

    assert_eq!(delegate.call(req).unwrap(), "achado");
    let requests = requests.lock().unwrap();
    let [request] = requests.as_slice() else { panic!("esperada uma requisição") };
    assert_eq!(request.model, "anthropic/modelo");
    assert!(request.tools.is_empty());
    assert_eq!(request.max_tokens, Some(768));
    assert!(request.messages[0].content.contains("documento.md:1:"));
}

#[test]
fn remote_model_not_allowed_is_not_called() {
    let root = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
    let registry = ProviderRegistry::new().with_allowed_models(
        [("test-api".into(), vec!["outro-modelo".into()])].into_iter().collect(),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Remote { requests: requests.clone(), reply: Reply::Text }));

    let err = remote_delegate(root.path(), &runtime, registry)
        .call(json!({"agent":"writer","brief":"Redija"}))
        .unwrap_err();
    assert!(err.to_string().contains("não permitido"));
    assert!(requests.lock().unwrap().is_empty());
}

#[test]
fn batch_rejects_disallowed_model_before_writing() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("documento.md");
    fs::write(&file, "antigo").unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
    let registry = ProviderRegistry::new().with_allowed_models(
        [("test-api".into(), vec!["permitido".into()])].into_iter().collect(),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Remote { requests: requests.clone(), reply: Reply::Text }));
    let delegate = Arc::new(DelegateTool::with_backends(
        root.path().into(), Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root.path(), Agent::Explore), AgentBackend::Remote {
            registry, provider: "test-api".into(), model: "proibido".into(), runtime: runtime.handle().clone(),
        }),
        (AgentConfig::load(root.path(), Agent::Writer), AgentBackend::Local(Arc::new(GeneratorSlot::new(Arc::new(Local))))),
    ));
    let tools = coordinator_tools(ToolRegistry::new(), delegate);
    let err = tools.get("delegate_batch").unwrap().call(json!({"items":[
        {"id":"write", "request":{"agent":"writer","brief":"Substitua","path":"documento.md","apply":true,"old":"antigo"}},
        {"id":"invalid", "request":{"agent":"explore","brief":"Busque","terms":["antigo"]}}
    ]})).unwrap_err().to_string();
    for expected in ["invalid", "explore", "test-api", "proibido", "permitido"] {
        assert!(err.contains(expected), "{err}");
    }
    assert_eq!(fs::read_to_string(file).unwrap(), "antigo");
    assert!(requests.lock().unwrap().is_empty());
    for spec in tools.specs_for_mode(AgentMode::Execution) {
        assert!(spec.description.contains("explore") && spec.description.contains("writer"));
        if spec.name == "delegate_batch" {
            assert!(spec.description.contains("sem atomicidade"));
        }
    }
}
#[test]
fn remote_failure_does_not_apply_partial_output() {
    for (reply, expected_error) in [
        (Reply::PartialError, "falha de teste"),
        (Reply::PartialEof, "sem confirmação"),
        (Reply::Incomplete, "incomplete"),
        (Reply::Pending, "tempo"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("documento.md");
        fs::write(&file, "antigo").unwrap();
        fs::create_dir_all(root.path().join("configs/subagents")).unwrap();
        fs::write(
            root.path().join("configs/subagents/writer.ron"),
            r#"(description:"redator",when_to_use:"redigir",prompt:"redija",model:"lfm3",context_bytes:256,max_output_tokens:16,timeout_secs:1)"#,
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
        let registry = ProviderRegistry::new();
        let requests = Arc::new(Mutex::new(Vec::new()));
        registry.register(Arc::new(Remote { requests: requests.clone(), reply }));
        let err = remote_delegate(root.path(), &runtime, registry).call(
            json!({"agent":"writer","brief":"Redija","path":"documento.md","apply":true,"old":"antigo"}),
        ).unwrap_err();
        let err = err.to_string();
        assert!(err.contains(expected_error), "{err}");
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert_eq!(fs::read_to_string(&file).unwrap(), "antigo");
    }
}

fn build(root: &Path, mode: Arc<AtomicU8>, slot: Arc<GeneratorSlot>) -> Arc<DelegateTool> {
    Arc::new(DelegateTool::new(
        root.to_path_buf(),
        mode,
        (AgentConfig::load(root, Agent::Explore), slot.clone()),
        (AgentConfig::load(root, Agent::Writer), slot),
    ))
}

struct Direct(&'static str);

impl Tool for Direct {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: self.0.into(), description: String::new(), schema: json!({}) }
    }

    fn effect(&self, _: &Value) -> Effect {
        Effect::Opaque
    }

    fn call(&self, _: Value) -> Result<String, ToolError> {
        panic!("coordinator must not invoke direct project tools")
    }
}

#[test]
fn coordinator_only_gets_delegation_for_project_io_in_all_modes() {
    let temp = tempfile::tempdir().unwrap();
    let mode = Arc::new(AtomicU8::new(AgentMode::Execution.as_u8()));
    let delegate = build(temp.path(), mode, Arc::new(GeneratorSlot::empty()));
    let mut tools = ToolRegistry::new();
    for name in ["read", "lookup", "write", "edit", "docs", "exec", "mcp", "shell", "pipeline"] {
        tools.register(Arc::new(Direct(name)));
    }
    let tools = coordinator_tools(tools, delegate.clone());
    for mode in [AgentMode::Execution, AgentMode::Sdd, AgentMode::Docs] {
        let specs = tools.specs_for_mode(mode);
        assert_eq!(specs.len(), 2);
        assert!(specs.iter().any(|spec| spec.name == "delegate_batch"));
        let schema = &specs.iter().find(|spec| spec.name == "delegate").unwrap().schema["properties"];
        assert_eq!(schema["agent"]["enum"], json!(["explore", "writer"]));
        assert_eq!(schema.get("apply").is_some(), mode == AgentMode::Execution);
        assert!(delegate.section(mode).contains("modelo local indisponível"));
    }
    assert!(delegate.call(json!({"agent":"writer", "brief":"Escreva"})).unwrap_err().to_string().contains("sem fallback remoto"));
}

#[test]
fn local_explore_gets_evidence_and_writer_cannot_apply_in_read_only_modes() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("documento.md");
    fs::write(&file, "# Título\ntexto antigo\nfim\n").unwrap();
    let mode = Arc::new(AtomicU8::new(AgentMode::Execution.as_u8()));
    let delegate = build(temp.path(), mode.clone(), Arc::new(GeneratorSlot::new(Arc::new(Local))));
    let found = delegate.call(json!({"agent":"explore", "brief":"Localize a evidência", "terms":["antigo"]})).unwrap();
    assert!(found.contains("documento.md:2"));
    for path in [".", "", "documento.md"] {
        let found = delegate.call(json!({
            "agent": "explore", "brief": "Localize a evidência",
            "path": path, "terms": ["antigo"], "old": "", "apply": false
        })).unwrap();
        assert!(found.contains("documento.md:2"), "{path:?}: {found}");
    }
    for (path, old, apply) in [("..", "", false), (".", "antigo", false), (".", "", true)] {
        assert!(delegate.call(json!({
            "agent": "explore", "brief": "Localize a evidência",
            "path": path, "terms": ["antigo"], "old": old, "apply": apply
        })).is_err());
    }
    assert!(delegate.call(json!({
        "agent": "writer", "brief": "Escreva", "path": ".", "apply": true, "old": ""
    })).is_err());
    let apply = json!({"agent":"writer", "brief":"Substitua o termo", "path":"documento.md", "apply":true, "old":"antigo"});
    for read_only in [AgentMode::Sdd, AgentMode::Docs] {
        mode.store(read_only.as_u8(), Ordering::SeqCst);
        assert!(delegate.call(apply.clone()).is_err());
        assert_eq!(delegate.call(json!({"agent":"writer", "brief":"Redija um rascunho"})).unwrap(), "novo");
        assert!(fs::read_to_string(&file).unwrap().contains("antigo"));
    }
    mode.store(AgentMode::Execution.as_u8(), Ordering::SeqCst);
    delegate.call(apply).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "# Título\ntexto novo\nfim\n");
    assert!(delegate.call(json!({"agent":"writer", "brief":"Crie", "path":"../fora.txt", "apply":true})).is_err());
}
