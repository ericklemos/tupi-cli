//! Execução serial e limitada de delegações com dependências explícitas.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tupi_kernel::{AgentMode, Effect, ModeMask, Tool, ToolError, ToolSpec};

use crate::subagents::DelegateTool;

const MAX_ITEMS: usize = 8;
const MAX_SECONDS: u64 = 600;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    #[serde(default)]
    depends_on: Vec<String>,
    request: Value,
}

pub(crate) struct DelegateBatch(Arc<DelegateTool>);

impl DelegateBatch {
    pub(crate) fn new(delegate: Arc<DelegateTool>) -> Self { Self(delegate) }
}

impl Tool for DelegateBatch {
    fn spec(&self) -> ToolSpec { self.spec_for_mode(AgentMode::Execution) }

    fn spec_for_mode(&self, mode: AgentMode) -> ToolSpec {
        let delegate = self.0.spec_for_mode(mode);
        ToolSpec {
            name: "delegate_batch".into(),
            description: format!(
                "Até 8 delegações em ordem; depends_on aponta IDs anteriores. Todas as configurações são verificadas antes da primeira geração. Falhas bloqueiam dependentes; sem atomicidade. Status: {}.",
                self.0.status_description()
            ),
            schema: json!({"type":"object", "required":["items"], "properties":{
                "items":{"type":"array", "minItems":1, "maxItems":MAX_ITEMS, "items":{
                    "type":"object", "required":["id","request"], "properties":{
                        "id":{"type":"string"}, "depends_on":{"type":"array", "items":{"type":"string"}},
                        "request":delegate.schema
                    }
                }}
            }})
        }
    }

    fn effect(&self, _: &Value) -> Effect { Effect::Opaque }

    fn mode_mask(&self) -> ModeMask {
        ModeMask::EXECUTION.union(ModeMask::SDD).union(ModeMask::DOCS)
    }

    fn call(&self, arguments: Value) -> Result<String, ToolError> {
        let batch: Batch = serde_json::from_value(arguments)
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        if batch.items.is_empty() || batch.items.len() > MAX_ITEMS {
            return Err(ToolError::InvalidArguments(format!("items deve conter 1 a {MAX_ITEMS} itens")));
        }
        let mut seen = HashSet::new();
        for item in &batch.items {
            if item.id.trim().is_empty() || item.id.len() > 80 || !seen.insert(item.id.clone()) {
                return Err(ToolError::InvalidArguments("ID vazio, longo ou duplicado".into()));
            }
            if !item.request.is_object() || item.depends_on.iter().any(|id| id == &item.id || !seen.contains(id)) {
                return Err(ToolError::InvalidArguments("request deve ser objeto e dependências devem apontar itens anteriores".into()));
            }
            self.0.validate_batch_request(&item.request)?;
            self.0.validate_batch_backend(&item.request).map_err(|error| with_item_context(&item.id, error))?;
        }
        let deadline = Instant::now() + Duration::from_secs(MAX_SECONDS);
        let mut states = HashMap::new();
        let mut results = Vec::new();
        for item in batch.items {
            let (status, result) = if tupi_kernel::is_tool_cancelled() || Instant::now() >= deadline {
                ("blocked", "cancelado ou tempo do lote esgotado".to_string())
            } else if item.depends_on.iter().any(|id| states.get(id) != Some(&true)) {
                ("blocked", "dependência não concluída".to_string())
            } else {
                match self.0.call(item.request) {
                    Ok(result) => ("ok", result),
                    Err(error) => ("error", error.to_string()),
                }
            };
            states.insert(item.id.clone(), status == "ok");
            results.push(json!({"id":item.id,"status":status,"result":result}));
        }
        Ok(json!({"items":results}).to_string())
    }
}

fn with_item_context(item_id: &str, error: ToolError) -> ToolError {
    let context = |message: String| format!("item '{item_id}': {message}");
    match error {
        ToolError::InvalidArguments(message) => ToolError::InvalidArguments(context(message)),
        ToolError::OutsideRoot(message) => ToolError::OutsideRoot(context(message)),
        ToolError::NotFound(message) => ToolError::NotFound(context(message)),
        ToolError::SymbolNotFound(message) => ToolError::SymbolNotFound(context(message)),
        ToolError::UnknownHandle(message) => ToolError::UnknownHandle(context(message)),
        ToolError::Ambiguous(message) => ToolError::Ambiguous(context(message)),
        ToolError::StaleHash(message) => ToolError::StaleHash(context(message)),
        ToolError::InvalidSyntax(message) => ToolError::InvalidSyntax(context(message)),
        ToolError::Other(message) => ToolError::Other(context(message)),
    }
}
