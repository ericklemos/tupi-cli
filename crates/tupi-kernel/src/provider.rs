use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;
use tupi_domain::{Message, ThinkingMode, ToolCall};

use crate::{ProviderError, ToolSpec};

/// Provedores que o `/connect` sabe conectar sem credencial prévia.
pub const CONNECTABLE_PROVIDER_IDS: &[&str] = &["antigravity", "openai-plan", "openrouter"];

/// Subconjunto que autentica por chave de API (a cauda de `/connect` é segredo).
pub const KEY_BASED_PROVIDER_IDS: &[&str] = &["openrouter"];

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// Teto de tokens da resposta. `None` deixa o padrão do provedor.
    pub max_tokens: Option<usize>,
    /// Quando verdadeiro, o provedor não pode elevar o teto para raciocínio.
    pub strict_max_tokens: bool,
    /// Esforço de raciocínio pedido pela sessão. `None` significa "não manda
    /// campo nenhum" — o mesmo que `ThinkingMode::Auto` —, então provider que
    /// ignora o campo continua correto.
    pub thinking: Option<ThinkingMode>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            messages,
            tools: Vec::new(),
            max_tokens: None,
            strict_max_tokens: false,
            thinking: None,
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    /// `0` significa "sem teto": a chave não é enviada ao provedor.
    pub fn with_max_tokens(mut self, max_tokens: usize) -> Self {
        self.max_tokens = (max_tokens > 0).then_some(max_tokens);
        self
    }

    /// Solicita uma geração curta, sem orçamento extra de raciocínio.
    pub fn with_strict_max_tokens(mut self, max_tokens: usize) -> Self {
        self.strict_max_tokens = max_tokens > 0;
        self.with_max_tokens(max_tokens).with_thinking(ThinkingMode::Off)
    }

    /// Esforço explícito de raciocínio para este request. `Auto` é o padrão e
    /// continua sendo omitir o campo, então vira `None`.
    pub fn with_thinking(mut self, thinking: ThinkingMode) -> Self {
        self.thinking = (!thinking.is_auto()).then_some(thinking);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvent {
    /// Primeiro chunk chegou do provedor. Não carrega conteúdo; serve para
    /// medir TTFT antes de o parser produzir texto, tool call ou usage.
    Started,
    Text(String),
    /// Chain-of-thought do thinking mode, em deltas. Precisa ser devolvido ao
    /// provedor junto da mensagem do assistente quando a requisição leva tools.
    Reasoning(String),
    ToolCalls(Vec<ToolCall>),
    /// O provedor encerrou a resposta e disse por quê (`stop`, `length`, …).
    /// Vem depois de texto/tool calls e antes do fim do stream. `length`
    /// significa que a resposta foi cortada no teto de tokens.
    Finished(String),
    /// Mensagem transitória do provedor: download, carga de modelo, aviso.
    /// Não é conteúdo do assistente; o app publica como `Event::Notice`.
    Notice(String),
    /// O que o provedor reportou de consumo. Cada campo é opcional porque
    /// nem todo provedor manda tudo, e nem sempre no mesmo chunk.
    Usage {
        prompt_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        completion_tokens: Option<u64>,
    },
}

pub type ProviderStream = Pin<Box<dyn Stream<Item = Result<ProviderEvent, ProviderError>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;

    async fn list_models(&self) -> Result<Vec<String>, ProviderError>;

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError>;

    /// Corpo exato da última requisição enviada ao provedor, para depuração.
    fn last_payload(&self) -> Option<serde_json::Value> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::ChatRequest;
    use tupi_domain::ThinkingMode;

    #[test]
    fn new_starts_without_thinking_so_auto_omits_the_field() {
        let request = ChatRequest::new("m", Vec::new());
        assert_eq!(request.thinking, None);
    }

    #[test]
    fn with_thinking_carries_an_explicit_level() {
        let request = ChatRequest::new("m", Vec::new()).with_thinking(ThinkingMode::High);
        assert_eq!(request.thinking, Some(ThinkingMode::High));
    }

    #[test]
    fn with_thinking_auto_is_the_same_as_omitting_it() {
        let request = ChatRequest::new("m", Vec::new()).with_thinking(ThinkingMode::Auto);
        assert_eq!(request.thinking, None);
    }
}
