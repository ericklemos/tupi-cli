use tupi_domain::{Message, ThinkingMode, ToolCall};
use tupi_kernel::{ChatRequest, ToolSpec};
use tupi_providers::openrouter::{OpenRouterCredentials, build_body, parse_models};

fn read_spec() -> ToolSpec {
    ToolSpec {
        name: "read".into(),
        description: "lê".into(),
        schema: serde_json::json!({"type": "object"}),
    }
}

#[test]
fn body_has_model_messages_and_stream() {
    let request = ChatRequest::new("openrouter/auto", vec![Message::user("oi")]);

    let body = build_body(&request);

    assert_eq!(body["model"], "openrouter/auto");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "oi");
    assert!(body.get("reasoning").is_none());
}

#[test]
fn body_includes_tools_when_present() {
    let request = ChatRequest::new("openrouter/auto", vec![Message::user("oi")])
        .with_tools(vec![read_spec()]);
    let body = build_body(&request);

    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["name"], "read");
}

#[test]
fn body_omits_tools_when_empty() {
    let request = ChatRequest::new("openrouter/auto", vec![Message::user("oi")]);
    let body = build_body(&request);

    assert!(body.get("tools").is_none());
}

#[test]
fn body_carries_max_tokens() {
    let request =
        ChatRequest::new("openrouter/auto", vec![Message::user("oi")]).with_max_tokens(1234);
    let body = build_body(&request);

    assert_eq!(body["max_tokens"], 1234);

    let zero = ChatRequest::new("openrouter/auto", vec![Message::user("oi")]).with_max_tokens(0);
    assert!(build_body(&zero).get("max_tokens").is_none());
}

#[test]
fn body_omits_reasoning_when_auto() {
    let plain = build_body(&ChatRequest::new(
        "openrouter/auto",
        vec![Message::user("oi")],
    ));
    assert!(plain.get("reasoning").is_none());

    let auto = ChatRequest::new("openrouter/auto", vec![Message::user("oi")])
        .with_thinking(ThinkingMode::Auto);
    assert!(build_body(&auto).get("reasoning").is_none());
}

#[test]
fn body_maps_every_effort_level() {
    let effort = |thinking: ThinkingMode| {
        let request =
            ChatRequest::new("openrouter/auto", vec![Message::user("oi")]).with_thinking(thinking);
        build_body(&request)["reasoning"]["effort"].clone()
    };

    assert_eq!(effort(ThinkingMode::Off), serde_json::json!("none"));
    assert_eq!(effort(ThinkingMode::Low), serde_json::json!("low"));
    assert_eq!(effort(ThinkingMode::Medium), serde_json::json!("medium"));
    assert_eq!(effort(ThinkingMode::High), serde_json::json!("high"));
    assert_eq!(effort(ThinkingMode::XHigh), serde_json::json!("xhigh"));
}

#[test]
fn assistant_reasoning_is_replayed_only_when_non_empty() {
    let call = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: "{}".into(),
    };
    let request = ChatRequest::new(
        "openrouter/auto",
        vec![
            Message::user("oi"),
            Message::assistant_with_calls("", vec![call]).with_reasoning("penso no passo"),
            Message::tool("c1", "resultado"),
            Message::assistant("sem pensar"),
            Message::assistant("vazio").with_reasoning(""),
        ],
    )
    .with_tools(vec![read_spec()]);

    let body = build_body(&request);

    assert_eq!(body["messages"][1]["reasoning"], "penso no passo");
    assert!(body["messages"][1].get("reasoning_content").is_none());
    assert!(body["messages"][3].get("reasoning").is_none());
    assert!(body["messages"][4].get("reasoning").is_none());
    assert!(body["messages"][0].get("reasoning").is_none());
}

#[test]
fn assistant_tool_calls_are_serialized() {
    let call = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: "{\"path\":\"a.rs\"}".into(),
    };
    let request = ChatRequest::new(
        "openrouter/auto",
        vec![
            Message::assistant_with_calls("", vec![call]),
            Message::tool("c1", "resultado"),
        ],
    );
    let body = build_body(&request);

    assert_eq!(body["messages"][0]["role"], "assistant");
    assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "c1");
    assert_eq!(
        body["messages"][0]["tool_calls"][0]["function"]["name"],
        "read"
    );
    assert_eq!(body["messages"][1]["role"], "tool");
    assert_eq!(body["messages"][1]["tool_call_id"], "c1");
}

#[test]
fn parse_models_reads_data_ids_and_skips_invalid() {
    let body = r#"{
        "data": [
            {"id": "openrouter/auto"},
            {"id": "anthropic/claude-3.5-sonnet:beta"},
            {"object": "model"}
        ]
    }"#;

    let models = parse_models(body).unwrap();

    assert_eq!(
        models,
        vec![
            "openrouter/auto".to_string(),
            "anthropic/claude-3.5-sonnet:beta".to_string()
        ]
    );
}

#[test]
fn parse_models_without_data_is_protocol_error() {
    assert!(parse_models("{}").is_err());
}

#[test]
fn credentials_round_trip_and_reject_empty_key() {
    let creds = OpenRouterCredentials {
        api_key: "sk-or-abc".into(),
    };

    let json = creds.to_json_string().unwrap();
    assert_eq!(OpenRouterCredentials::from_json_str(&json), Some(creds));
    assert_eq!(
        OpenRouterCredentials::from_json_str(r#"{"api_key":"   "}"#),
        None
    );
    assert_eq!(OpenRouterCredentials::from_json_str("{}"), None);
}
