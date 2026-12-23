use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use serde_json::json;
use tupi_kernel::{AgentMode, ToolError, ToolRegistry};
use tupi_kernel::generate::GeneratorSlot;
use tupi_kernel::generate::{Generator, GenerateError};
use tupi_tools::subagents::{Agent, AgentBackend, AgentConfig, DelegateTool, coordinator_tools};

struct GeneratorStub;
impl Generator for GeneratorStub {
    fn model_id(&self) -> &str { "local-test" }
    fn generate(&self, _: &str, _: usize) -> Result<String, GenerateError> { Ok("resposta local".into()) }
}

struct CountingGenerator(Arc<AtomicUsize>);
impl Generator for CountingGenerator {
    fn model_id(&self) -> &str { "counting-test" }
    fn generate(&self, _: &str, _: usize) -> Result<String, GenerateError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("resposta local".into())
    }
}

fn registered(root: &std::path::Path, mode: AgentMode) -> ToolRegistry {
    let slot = Arc::new(GeneratorSlot::new(Arc::new(GeneratorStub)));
    let delegate = Arc::new(DelegateTool::new(root.into(), Arc::new(AtomicU8::new(mode.as_u8())),
        (AgentConfig::load(root, Agent::Explore), slot.clone()),
        (AgentConfig::load(root, Agent::Writer), slot)));
    coordinator_tools(ToolRegistry::new(), delegate)
}

#[test]
fn batch_returns_multiple_local_results_in_one_call() {
    let root = tempfile::tempdir().unwrap();
    let tools = registered(root.path(), AgentMode::Sdd);
    assert!(tools.specs_for_mode(AgentMode::Sdd).iter().any(|s| s.name == "delegate_batch"));
    let result = tools.get("delegate_batch").unwrap().call(json!({"items":[
        {"id":"a", "request":{"agent":"writer","brief":"um"}},
        {"id":"b", "depends_on":["a"], "request":{"agent":"writer","brief":"dois"}}
    ]})).unwrap();
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["items"][0]["result"], "resposta local");
    assert_eq!(result["items"][1]["status"], "ok");
}

#[test]
fn batch_explore_accepts_root_and_empty_optional_fields() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("texto.md"), "um termo literal").unwrap();
    let tools = registered(root.path(), AgentMode::Execution);
    let result = tools.get("delegate_batch").unwrap().call(json!({"items":[
        {"id":"a", "request":{"agent":"explore","brief":"Busque","terms":["literal"],"path":".","old":""}},
        {"id":"b", "request":{"agent":"explore","brief":"Busque","terms":["literal"],"path":"","old":""}}
    ]})).unwrap();
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    for item in result["items"].as_array().unwrap() {
        assert_eq!(item["result"], "resposta local");
    }
}

#[test]
fn batch_does_not_start_items_after_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let tools = registered(root.path(), AgentMode::Execution);
    let batch = tools.get("delegate_batch").unwrap();
    let flag = Arc::new(AtomicBool::new(true));
    let output = tupi_kernel::with_tool_cancel(flag, || batch.call(json!({"items":[
        {"id":"a", "request":{"agent":"writer","brief":"um"}}
    ]}))).unwrap();
    let result: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["items"][0]["status"], "blocked");
}

#[test]
fn batch_rejects_duplicate_ids_and_forward_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let tools = registered(root.path(), AgentMode::Execution);
    let batch = tools.get("delegate_batch").unwrap();
    let request = json!({"agent":"writer","brief":"um"});
    for items in [
        json!([{"id":"a","request":request}, {"id":"a","request":request}]),
        json!([{"id":"a","depends_on":["b"],"request":request}, {"id":"b","request":request}]),
        json!([]),
    ] {
        assert!(batch.call(json!({"items":items})).is_err());
    }
}

#[test]
fn batch_rejects_writes_in_sdd_before_any_item_runs() {
    let root = tempfile::tempdir().unwrap();
    let tools = registered(root.path(), AgentMode::Sdd);
    let batch = tools.get("delegate_batch").unwrap();
    let result = batch.call(json!({"items":[
        {"id":"a","request":{"agent":"writer","brief":"um"}},
        {"id":"b","request":{"agent":"writer","brief":"alterar","apply":true,"path":"a.md"}}
    ]}));
    assert!(result.is_err());
    assert!(!root.path().join("a.md").exists());
}

#[test]
fn batch_rejects_unavailable_backend_before_running_any_item() {
    let root = tempfile::tempdir().unwrap();
    let slot = Arc::new(GeneratorSlot::empty());
    let delegate = Arc::new(DelegateTool::new(root.path().into(), Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root.path(), Agent::Explore), slot.clone()),
        (AgentConfig::load(root.path(), Agent::Writer), slot)));
    let tools = coordinator_tools(ToolRegistry::new(), delegate);
    let batch = tools.get("delegate_batch").expect("batch deve estar no catálogo");
    let error = batch.call(json!({"items":[
        {"id":"a", "request":{"agent":"writer","brief":"primeiro"}},
        {"id":"b", "depends_on":["a"], "request":{"agent":"writer","brief":"dependente"}},
        {"id":"c", "request":{"agent":"writer","brief":"independente"}}
    ]})).unwrap_err();
    assert!(matches!(&error, ToolError::Other(message) if message.contains("item 'a'") && message.contains("modelo local de writer indisponível")));
}

#[test]
fn unavailable_agent_blocks_the_entire_batch() {
    let root = tempfile::tempdir().unwrap();
    let delegate = Arc::new(DelegateTool::with_backends(
        root.path().into(),
        Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root.path(), Agent::Explore), AgentBackend::Unavailable("modelo inválido".into())),
        (AgentConfig::load(root.path(), Agent::Writer), AgentBackend::Local(Arc::new(GeneratorSlot::new(Arc::new(GeneratorStub))))),
    ));
    let tools = coordinator_tools(ToolRegistry::new(), delegate);
    let error = tools.get("delegate_batch").unwrap().call(json!({"items":[
        {"id":"a", "request":{"agent":"explore","brief":"busque","terms":["algo"]}},
        {"id":"b", "depends_on":["a"], "request":{"agent":"writer","brief":"dependente"}},
        {"id":"c", "request":{"agent":"writer","brief":"independente"}}
    ]})).unwrap_err();
    assert!(matches!(&error, ToolError::Other(message) if message.contains("item 'a'") && message.contains("modelo inválido")));
}

#[test]
fn batch_preflight_prevents_generation_before_later_backend_failure() {
    // The first request has evidence and would invoke the generator without preflight.
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("evidence.txt"), "x").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let delegate = Arc::new(DelegateTool::with_backends(
        root.path().into(),
        Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root.path(), Agent::Explore), AgentBackend::Local(Arc::new(GeneratorSlot::new(Arc::new(CountingGenerator(calls.clone())))))),
        (AgentConfig::load(root.path(), Agent::Writer), AgentBackend::Unavailable("writer indisponível".into())),
    ));
    let tools = coordinator_tools(ToolRegistry::new(), delegate);
    let error = tools.get("delegate_batch").unwrap().call(json!({"items":[
        {"id":"first", "request":{"agent":"explore","brief":"primeiro","terms":["x"]}},
        {"id":"later", "request":{"agent":"writer","brief":"depois"}}
    ]})).unwrap_err();
    assert!(matches!(&error, ToolError::Other(message) if message.contains("item 'later'") && message.contains("writer indisponível")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn batch_rejects_invalid_requests_before_running_any_item() {
    let root = tempfile::tempdir().unwrap();
    let slot = Arc::new(GeneratorSlot::empty());
    let delegate = Arc::new(DelegateTool::new(root.path().into(), Arc::new(AtomicU8::new(AgentMode::Execution.as_u8())),
        (AgentConfig::load(root.path(), Agent::Explore), slot.clone()),
        (AgentConfig::load(root.path(), Agent::Writer), slot)));
    let tools = coordinator_tools(ToolRegistry::new(), delegate);
    let batch = tools.get("delegate_batch").unwrap();
    assert!(batch.call(json!({"items":[
        {"id":"a", "request":{"agent":"writer","brief":"primeiro"}},
        {"id":"b", "request":{"agent":"invalid","brief":"invalido"}}
    ]})).is_err());
}
