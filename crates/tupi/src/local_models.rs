//! Embeddings por llama.cpp e geração pelo mesmo provedor local do chat.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tupi_domain::{Message, ThinkingMode};
use tupi_kernel::generate::{GenerateError, Generator, GeneratorSlot};
use tupi_kernel::{ChatRequest, Provider, ProviderEvent};

const LFM3: &str = tupi_providers::local::MODEL_ID;

pub fn lfm3_slot(provider: Arc<dyn Provider>) -> Arc<GeneratorSlot> {
    Arc::new(GeneratorSlot::new(Arc::new(SharedGenerator {
        provider,
        runtime: tokio::runtime::Handle::current(),
    })))
}

struct SharedGenerator {
    provider: Arc<dyn Provider>,
    runtime: tokio::runtime::Handle,
}

impl Generator for SharedGenerator {
    fn model_id(&self) -> &str {
        "local/lfm3"
    }

    fn generate(&self, prompt: &str, max_tokens: usize) -> Result<String, GenerateError> {
        let cancel = tupi_kernel::current_tool_cancel();
        let run = || self.runtime.block_on(async {
            let generation = generate_lfm3(self.provider.as_ref(), prompt, max_tokens);
            let cancelled = async {
                let Some(cancel) = cancel else {
                    return std::future::pending::<()>().await;
                };
                while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::select! {
                result = tokio::time::timeout(Duration::from_secs(120), generation) => {
                    result.map_err(|_| GenerateError::Inference("tempo de geração esgotado".into()))?
                }
                () = cancelled => Err(GenerateError::Inference("geração cancelada".into())),
            }
        });
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(run)
            }
            Ok(_) => Err(GenerateError::Unavailable(
                "a geração síncrona requer um worker bloqueante".into(),
            )),
            Err(_) => run(),
        }
    }
}

async fn generate_lfm3(
    provider: &dyn Provider,
    prompt: &str,
    max_tokens: usize,
) -> Result<String, GenerateError> {
    let request = ChatRequest::new(LFM3, vec![Message::user(prompt)])
        .with_max_tokens(max_tokens)
        .with_thinking(ThinkingMode::Off);
    let mut stream = provider
        .stream_chat(request)
        .await
        .map_err(|err| GenerateError::Unavailable(err.to_string()))?;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event.map_err(|err| GenerateError::Inference(err.to_string()))? {
            ProviderEvent::Text(chunk) => text.push_str(&chunk),
            ProviderEvent::ToolCalls(_) => {
                return Err(GenerateError::Inference("geração retornou chamadas de tool".into()));
            }
            ProviderEvent::Finished(reason) => match reason.as_str() {
                "length" | "max_tokens" => {
                    if text.trim().is_empty() {
                        return Err(GenerateError::Inference(format!(
                            "motor encerrou por limite de tokens ({reason}) sem produzir texto visível; teto de saída: {max_tokens} tokens"
                        )));
                    }
                    return Err(GenerateError::Truncated {
                        reason,
                        max_tokens,
                        text,
                    });
                }
                "content_filter" => {
                    return Err(GenerateError::Inference(
                        "motor encerrou por filtro de conteúdo (content_filter)".into(),
                    ));
                }
                _ => {}
            },
            _ => {}
        }
    }
    if text.trim().is_empty() {
        Err(GenerateError::Inference("geração sem texto".into()))
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tupi_kernel::{ChatRequest, Provider, ProviderError, ProviderEvent, ProviderStream};

    struct LocalStub(&'static str);

    #[async_trait::async_trait]
    impl Provider for LocalStub {
        fn id(&self) -> &str { "local" }

        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(vec!["lfm3".into()])
        }

        async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
            assert_eq!(request.model, "lfm3");
            assert_eq!(request.max_tokens, Some(64));
            Ok(Box::pin(futures_util::stream::iter([
                Ok(ProviderEvent::Text("resumo".into())),
                Ok(ProviderEvent::Finished(self.0.into())),
            ])))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn generator_routes_to_the_canonical_chat_model() {
        let slot = lfm3_slot(Arc::new(LocalStub("stop")));
        let text = tokio::task::spawn_blocking(move || {
            let generator = slot.get().unwrap();
            assert_eq!(generator.model_id(), "local/lfm3");
            generator.generate("resuma", 64).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(text, "resumo");
    }

    #[tokio::test]
    async fn generator_reports_the_actual_stop_reason() {
        for (reason, expected) in [
            ("length", "limite de saída de 64 tokens"),
            ("max_tokens", "limite de saída de 64 tokens"),
            ("content_filter", "filtro de conteúdo"),
        ] {
            let error = generate_lfm3(&LocalStub(reason), "resuma", 64)
                .await
                .unwrap_err();
            if reason != "content_filter" {
                assert!(matches!(&error, GenerateError::Truncated { text, .. } if text == "resumo"));
            }
            let error = error.to_string();
            assert!(error.contains(expected) && error.contains(reason), "{error}");
        }
    }
}

/// Carrega o embedder local. Sem a feature, apenas avisa e devolve `None`.
#[cfg(feature = "local-models")]
pub fn load_embedder(path: &std::path::Path) -> Option<Arc<dyn tupi_kernel::embed::Embedder>> {
    match tupi_infer::LlamaEmbedder::load(path) {
        Ok(embedder) => Some(Arc::new(embedder)),
        Err(error) => {
            tracing::warn!(%error, "embedder nao carregou");
            None
        }
    }
}

/// Variante headless: o binário não trouxe `llama.cpp`.
#[cfg(not(feature = "local-models"))]
pub fn load_embedder(path: &std::path::Path) -> Option<Arc<dyn tupi_kernel::embed::Embedder>> {
    tracing::warn!(
        path = %path.display(),
        "binário compilado sem `local-models`: embeddings locais desligados"
    );
    None
}
