use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tupi_domain::{Message, ToolCall};
use tupi_kernel::{ChatRequest, Provider, ProviderError, ProviderEvent};
use tupi_providers::openrouter::OpenRouterProvider;

fn response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn json_ok(body: &str) -> String {
    response("200 OK", "application/json", body)
}

fn sse_ok(body: &str) -> String {
    response("200 OK", "text/event-stream", body)
}

async fn serve(response: String) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0u8; 16 * 1024];
        let read = socket.read(&mut buffer).await.unwrap();
        let request = String::from_utf8_lossy(&buffer[..read]).to_string();
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

fn provider(base: String) -> OpenRouterProvider {
    OpenRouterProvider::new("sk-test").with_base_url(base)
}

#[tokio::test]
async fn models_request_carries_bearer_and_reads_ids() {
    let (base, server) = serve(json_ok(
        r#"{"data":[{"id":"openrouter/auto"},{"id":"anthropic/claude-3.5-sonnet"}]}"#,
    ))
    .await;

    let models = provider(base).list_models().await.unwrap();

    assert_eq!(
        models,
        vec![
            "openrouter/auto".to_string(),
            "anthropic/claude-3.5-sonnet".to_string()
        ]
    );

    let request = server.await.unwrap();
    assert!(request.starts_with("GET /models "), "{request}");
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test"),
        "{request}"
    );
}

#[tokio::test]
async fn models_401_surfaces_http_error() {
    let (base, _server) = serve(response(
        "401 Unauthorized",
        "application/json",
        r#"{"error":{"code":401,"message":"invalid key"}}"#,
    ))
    .await;

    let error = provider(base).list_models().await.unwrap_err();

    match error {
        ProviderError::Http { status, .. } => assert_eq!(status, 401),
        other => panic!("esperava Http, recebeu {other:?}"),
    }
}

#[tokio::test]
async fn validate_key_accepts_200_and_rejects_401() {
    let (base, server) = serve(json_ok(r#"{"data":{"label":"sk-test"}}"#)).await;
    provider(base).validate_key().await.unwrap();
    let request = server.await.unwrap();
    assert!(request.starts_with("GET /key "), "{request}");

    let (base, _server) = serve(response(
        "401 Unauthorized",
        "application/json",
        r#"{"error":{"code":401,"message":"invalid key"}}"#,
    ))
    .await;
    let error = provider(base).validate_key().await.unwrap_err();
    assert!(matches!(error, ProviderError::Http { status: 401, .. }));
}

#[tokio::test]
async fn stream_emits_started_reasoning_text_usage_and_finished() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"penso\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"ola\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":6}}}\n\n",
        "data: [DONE]\n\n"
    );
    let (base, _server) = serve(sse_ok(sse)).await;

    let mut stream = provider(base)
        .stream_chat(ChatRequest::new(
            "openrouter/auto",
            vec![Message::user("oi")],
        ))
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }

    assert_eq!(
        events,
        vec![
            ProviderEvent::Started,
            ProviderEvent::Reasoning("penso".to_string()),
            ProviderEvent::Text("ola".to_string()),
            ProviderEvent::Usage {
                prompt_tokens: Some(10),
                cached_tokens: Some(6),
                completion_tokens: Some(4),
            },
            ProviderEvent::Finished("stop".to_string()),
        ]
    );
}

#[tokio::test]
async fn stream_reassembles_fragmented_tool_calls() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\".rs\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let (base, _server) = serve(sse_ok(sse)).await;

    let mut stream = provider(base)
        .stream_chat(ChatRequest::new(
            "openrouter/auto",
            vec![Message::user("oi")],
        ))
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }

    assert!(events.contains(&ProviderEvent::ToolCalls(vec![ToolCall {
        id: "c1".to_string(),
        name: "read".to_string(),
        arguments: "{\"path\":\"a.rs\"}".to_string(),
    }])));
    assert_eq!(
        events.last(),
        Some(&ProviderEvent::Finished("stop".to_string()))
    );
}

async fn first_stream_error(body: &str) -> ProviderError {
    let (base, _server) = serve(sse_ok(body)).await;
    let mut stream = provider(base)
        .stream_chat(ChatRequest::new(
            "openrouter/auto",
            vec![Message::user("oi")],
        ))
        .await
        .unwrap();

    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first, ProviderEvent::Started);

    tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err()
}

#[tokio::test]
async fn stream_error_first_event_maps_numeric_code() {
    let error = first_stream_error(
        "data: {\"error\":{\"code\":429,\"message\":\"rate limit\"},\"choices\":[]}\n\n",
    )
    .await;

    match error {
        ProviderError::RateLimited {
            status, message, ..
        } => {
            assert_eq!(status, 429);
            assert!(message.contains("rate limit"));
        }
        other => panic!("esperava RateLimited, recebeu {other:?}"),
    }
}

#[tokio::test]
async fn stream_error_text_code_uses_502() {
    let error = first_stream_error(
        "data: {\"error\":{\"code\":\"provider_unavailable\",\"message\":\"sem provider\"},\"choices\":[]}\n\n",
    )
    .await;

    match error {
        ProviderError::Http { status, body } => {
            assert_eq!(status, 502);
            assert!(body.contains("provider_unavailable"), "{body}");
            assert!(body.contains("sem provider"), "{body}");
        }
        other => panic!("esperava Http 502, recebeu {other:?}"),
    }
}

#[tokio::test]
async fn stream_error_402_maps_to_quota() {
    let error = first_stream_error(
        "data: {\"error\":{\"code\":402,\"message\":\"sem créditos\"},\"choices\":[]}\n\n",
    )
    .await;

    assert!(matches!(
        error,
        ProviderError::QuotaExhausted {
            status: 402,
            reset: None,
            ..
        }
    ));
}

#[tokio::test]
async fn stalled_key_request_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 4096];
        let _ = socket.read(&mut buffer).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    });

    let provider =
        provider(format!("http://{addr}")).with_request_timeout(Duration::from_millis(50));
    let result = tokio::time::timeout(Duration::from_secs(1), provider.validate_key())
        .await
        .expect("a validação não pode pendurar");

    assert!(
        matches!(result, Err(ProviderError::Network(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn stream_keeps_text_when_the_same_delta_has_reasoning() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"r\",\"content\":\"c\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    let (base, _server) = serve(sse_ok(sse)).await;

    let mut stream = provider(base)
        .stream_chat(ChatRequest::new(
            "openrouter/auto",
            vec![Message::user("oi")],
        ))
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }

    assert_eq!(
        events,
        vec![
            ProviderEvent::Started,
            ProviderEvent::Reasoning("r".to_string()),
            ProviderEvent::Text("c".to_string()),
        ]
    );
}
