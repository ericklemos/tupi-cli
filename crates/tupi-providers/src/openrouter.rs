use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::unfold;
use serde::{Deserialize, Serialize};
use tupi_domain::{Role, ThinkingMode};
use tupi_kernel::{ChatRequest, Provider, ProviderError, ProviderEvent, ProviderStream};

use crate::deepseek::ToolCallAccumulator;
use crate::sse::{SseParser, extract_chunk, is_done};

pub const PROVIDER_ID: &str = "openrouter";
pub const DEFAULT_MODEL: &str = "openrouter/auto";

const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
const ENV_BASE_URL: &str = "TUPI_OPENROUTER_BASE_URL";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const STALL_TIMEOUT: Duration = Duration::from_secs(120);

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn base_url() -> String {
    env_value(ENV_BASE_URL).unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRouterCredentials {
    pub api_key: String,
}

impl OpenRouterCredentials {
    /// Chave ausente, JSON inválido ou campo vazio → `None`.
    pub fn from_json_str(text: &str) -> Option<Self> {
        let creds: Self = serde_json::from_str(text).ok()?;
        (!creds.api_key.trim().is_empty()).then_some(creds)
    }

    pub fn to_json_string(&self) -> Result<String, ProviderError> {
        serde_json::to_string_pretty(self).map_err(|error| {
            ProviderError::Protocol(format!("credenciais não serializáveis: {error}"))
        })
    }
}

pub struct OpenRouterProvider {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
    request_timeout: Duration,
    last_payload: std::sync::Mutex<Option<serde_json::Value>>,
}

impl OpenRouterProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("cliente HTTP válido");

        Self {
            client,
            api_key: api_key.into(),
            base_url: base_url(),
            request_timeout: REQUEST_TIMEOUT,
            last_payload: std::sync::Mutex::new(None),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// `GET {base}/key`: endpoint autenticado. `/models` é público e não prova
    /// que a chave é válida.
    pub async fn validate_key(&self) -> Result<(), ProviderError> {
        let url = format!("{}/key", self.base_url.trim_end_matches('/'));

        let response = self
            .client
            .get(url)
            .timeout(self.request_timeout)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::Http { status, body });
        }

        Ok(())
    }
}

#[async_trait]
impl Provider for OpenRouterProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn last_payload(&self) -> Option<serde_json::Value> {
        self.last_payload
            .lock()
            .ok()
            .and_then(|payload| payload.clone())
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));

        let response = self
            .client
            .get(url)
            .timeout(self.request_timeout)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::Http { status, body });
        }

        let body = response
            .text()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;

        parse_models(&body)
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));

        let body = build_body(&request);
        if let Ok(mut last) = self.last_payload.lock() {
            *last = Some(body.clone());
        }

        let response = self
            .client
            .post(url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::Http { status, body });
        }

        let state = StreamState {
            response,
            parser: SseParser::new(),
            pending: VecDeque::new(),
            ready: VecDeque::new(),
            calls: ToolCallAccumulator::new(),
            finish_reason: None,
            started: false,
            done: false,
        };

        let stream = unfold(state, |mut state| async move {
            loop {
                if let Some(event) = state.ready.pop_front() {
                    return Some((Ok(event), state));
                }

                if let Some(payload) = state.pending.pop_front() {
                    if is_done(&payload) {
                        state.done = true;
                        continue;
                    }

                    if let Some(error) = stream_error(&payload) {
                        return Some((Err(error), state));
                    }

                    match extract_chunk(&payload) {
                        Ok(chunk) => {
                            for delta in chunk.tool_calls {
                                state.calls.merge(delta);
                            }
                            if chunk.finish_reason.is_some() {
                                state.finish_reason = chunk.finish_reason.clone();
                            }
                            if let Some(reasoning) = chunk.reasoning {
                                state.ready.push_back(ProviderEvent::Reasoning(reasoning));
                            }
                            if let Some(text) = chunk.text {
                                state.ready.push_back(ProviderEvent::Text(text));
                            }
                            if chunk.prompt_tokens.is_some()
                                || chunk.cached_tokens.is_some()
                                || chunk.usage.is_some()
                            {
                                state.ready.push_back(ProviderEvent::Usage {
                                    prompt_tokens: chunk.prompt_tokens,
                                    cached_tokens: chunk.cached_tokens,
                                    completion_tokens: chunk.usage,
                                });
                            }
                            continue;
                        }
                        Err(error) => return Some((Err(error), state)),
                    }
                }

                if state.done {
                    if let Some(calls) = state.calls.finish() {
                        return Some((Ok(ProviderEvent::ToolCalls(calls)), state));
                    }
                    if let Some(reason) = state.finish_reason.take() {
                        if reason == "error" {
                            return Some((
                                Err(ProviderError::Http {
                                    status: 502,
                                    body: "stream encerrado com finish_reason=error".to_string(),
                                }),
                                state,
                            ));
                        }
                        return Some((Ok(ProviderEvent::Finished(reason)), state));
                    }
                    return None;
                }

                match tokio::time::timeout(STALL_TIMEOUT, state.response.chunk()).await {
                    Err(_) => {
                        return Some((
                            Err(ProviderError::Network(
                                "stream sem dados por 120 segundos".to_string(),
                            )),
                            state,
                        ));
                    }
                    Ok(Err(error)) => {
                        return Some((Err(ProviderError::Network(error.to_string())), state));
                    }
                    Ok(Ok(None)) => state.done = true,
                    Ok(Ok(Some(bytes))) => {
                        state.pending.extend(state.parser.push(&bytes));
                        if !state.started {
                            state.started = true;
                            return Some((Ok(ProviderEvent::Started), state));
                        }
                    }
                }
            }
        });

        Ok(Box::pin(stream))
    }
}

struct StreamState {
    response: reqwest::Response,
    parser: SseParser,
    pending: VecDeque<String>,
    /// Eventos já extraídos de um chunk que precisam sair antes do próximo.
    ready: VecDeque<ProviderEvent>,
    calls: ToolCallAccumulator,
    finish_reason: Option<String>,
    started: bool,
    done: bool,
}

/// Erro no meio do stream: o OpenRouter devolve HTTP 200 e coloca o erro no
/// topo do chunk, com `finish_reason: "error"`.
fn stream_error(payload: &str) -> Option<ProviderError> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let error = value.get("error")?;

    let message = error
        .get("message")
        .and_then(|message| message.as_str())
        .unwrap_or("erro no stream do provedor")
        .to_string();
    let code = error.get("code");
    let code_text = match code {
        Some(serde_json::Value::String(code)) => code.clone(),
        Some(code) => code.to_string(),
        None => "sem code".to_string(),
    };
    let body = format!("{code_text}: {message}");
    let status = code
        .and_then(|code| code.as_u64())
        .filter(|code| (100..=599).contains(code))
        .map(|code| code as u16);

    match status {
        Some(402) => Some(ProviderError::QuotaExhausted {
            status: 402,
            reset: None,
            message,
            body,
        }),
        Some(429) => Some(ProviderError::RateLimited {
            status: 429,
            retry_after: None,
            message,
            body,
        }),
        Some(status) => Some(ProviderError::Http { status, body }),
        None => Some(ProviderError::Http { status: 502, body }),
    }
}

pub fn build_body(request: &ChatRequest) -> serde_json::Value {
    let messages: Vec<serde_json::Value> = request
        .messages
        .iter()
        .map(|message| {
            let mut value = serde_json::json!({
                "role": message.role.as_str(),
                "content": message.content,
            });

            if !message.tool_calls.is_empty() {
                let calls: Vec<serde_json::Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        serde_json::json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": call.arguments,
                            }
                        })
                    })
                    .collect();
                value["tool_calls"] = serde_json::Value::Array(calls);
            }

            if let Some(call_id) = &message.tool_call_id {
                value["tool_call_id"] = serde_json::Value::String(call_id.clone());
            }

            // O OpenRouter devolve o texto em `reasoning` e não exige o campo
            // vazio em turnos com tools (diferente do DeepSeek).
            if message.role == Role::Assistant
                && let Some(reasoning) = message
                    .reasoning_content
                    .as_deref()
                    .filter(|reasoning| !reasoning.is_empty())
            {
                value["reasoning"] = serde_json::Value::String(reasoning.to_string());
            }

            value
        })
        .collect();

    let mut body = serde_json::json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });

    if !request.tools.is_empty() {
        body["tools"] = serde_json::Value::Array(tupi_kernel::tools_payload(&request.tools));
    }

    if let Some(max_tokens) = request.max_tokens {
        body["max_tokens"] = serde_json::json!(max_tokens);
    }

    // `auto` omite o objeto; o OpenRouter aplica o próprio padrão.
    if let Some(effort) = reasoning_effort(request.thinking) {
        body["reasoning"] = serde_json::json!({ "effort": effort });
    }

    body
}

/// Traduz a escada da sessão para `reasoning.effort`. Diferente do DeepSeek e
/// do `openai-plan`, o OpenRouter conhece o desligado (`none`).
fn reasoning_effort(thinking: Option<ThinkingMode>) -> Option<&'static str> {
    match thinking? {
        ThinkingMode::Auto => None,
        ThinkingMode::Off => Some("none"),
        ThinkingMode::Low => Some("low"),
        ThinkingMode::Medium => Some("medium"),
        ThinkingMode::High => Some("high"),
        ThinkingMode::XHigh => Some("xhigh"),
    }
}

pub fn parse_models(body: &str) -> Result<Vec<String>, ProviderError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| ProviderError::Protocol(format!("JSON inválido em /models: {error}")))?;

    let data = value
        .get("data")
        .and_then(|data| data.as_array())
        .ok_or_else(|| ProviderError::Protocol("campo 'data' ausente em /models".to_string()))?;

    Ok(data
        .iter()
        .filter_map(|model| {
            model
                .get("id")
                .and_then(|id| id.as_str())
                .map(str::to_string)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tupi_domain::Message;

    #[test]
    fn parse_models_without_data_is_protocol_error() {
        let error = parse_models("{}").unwrap_err();
        assert!(matches!(error, ProviderError::Protocol(_)));
    }

    #[test]
    fn build_body_has_streaming_and_model() {
        let body = build_body(&ChatRequest::new(DEFAULT_MODEL, vec![Message::user("oi")]));
        assert_eq!(body["model"], DEFAULT_MODEL);
        assert_eq!(body["stream"], true);
    }
}
