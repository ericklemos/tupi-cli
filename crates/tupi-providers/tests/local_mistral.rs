#![cfg(feature = "local-mistral")]
//! Aceite manual do LFM3 pelo provedor local.
//!
//! Roda só quando pedido, porque carrega os pesos reais:
//!   cargo test -p tupi-providers --features local-mistral --test local_mistral -- --ignored --nocapture

use futures_util::StreamExt;
use tupi_domain::{Message, ThinkingMode};
use tupi_kernel::{ChatRequest, Provider, ProviderEvent};

#[tokio::test]
#[ignore = "carrega o LFM3 real; requer o GGUF em ~/.tupi"]
async fn lfm3_answers_through_the_local_provider() {
    use tupi_providers::local::{Family, LocalProvider, available_memory, gpu_backend};

    let base = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".tupi");
    let quant = Family::Lfm3
        .choose(available_memory(), gpu_backend())
        .expect("VRAM/RAM para o LFM3");
    let artifact = Family::Lfm3.artifact(quant).unwrap();
    let path = tupi_providers::local::artifact_path(&base, artifact);
    assert!(path.is_file(), "cache necessário: {}", path.display());

    // Os dois provedores e os dois IDs devem servir o mesmo LFM3 residente.
    for id in ["lfm3", "lfm3-q4"] {
        let provider = LocalProvider::with_base(base.clone());
        let request = ChatRequest::new(id, vec![Message::user("Responda apenas: ok")])
            .with_max_tokens(24)
            .with_thinking(ThinkingMode::Off);
        let mut stream = provider.stream_chat(request).await.expect("stream do LFM3");

        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event.expect("evento do LFM3") {
                ProviderEvent::Text(chunk) => text.push_str(&chunk),
                ProviderEvent::Finished(_) => break,
                _ => {}
            }
        }
        assert!(!text.trim().is_empty(), "resposta vazia do LFM3 ({id})");
    }
}
