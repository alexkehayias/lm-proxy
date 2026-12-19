//! End-to-end tests for Claude Code server-side auto mode.

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::to_bytes;
use lm_proxy::config::{ClassifierConfig, ClassifierProtocol, Config, Upstream};
use lm_proxy::handler::ProxyService;
use serde_json::{Value, json};

fn config_with_classifier(
    upstream_url: String,
    classifier_base_url: String,
    protocol: ClassifierProtocol,
) -> Config {
    Config {
        upstreams: vec![Upstream {
            name: "default".to_string(),
            url: upstream_url,
        }],
        listen_addr: SocketAddr::from(([0, 0, 0, 0], 3000)),
        metrics: None,
        classifier: Some(ClassifierConfig {
            model: "classifier-model".to_string(),
            base_url: classifier_base_url,
            protocol,
            api_key: Some("classifier-key".to_string()),
            timeout: Duration::from_secs(5),
        }),
    }
}

fn request_body() -> Vec<u8> {
    json!({
        "model": "kimi-k3",
        "max_tokens": 256,
        "messages": [{"role": "user", "content": "List the files"}],
        "safeguards": [{
            "type": "dangerous_tool_use",
            "classifier_context": {
                "v": 1,
                "permission_mode": "auto",
                "live_cwd": "/tmp/sandbox",
                "trusted_directories": ["/tmp/sandbox"]
            }
        }]
    })
    .to_string()
    .into_bytes()
}

fn tool_use_response() -> String {
    json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "kimi-k3",
        "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls -la"}}
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 10, "output_tokens": 5}
    })
    .to_string()
}

fn openai_classifier_reply(verdicts: &str) -> String {
    json!({
        "choices": [{"message": {"content": verdicts}}]
    })
    .to_string()
}

async fn forward(proxy: &ProxyService, body: Vec<u8>) -> Value {
    let uri = "http://proxy.example.com/v1/messages"
        .parse::<hyper::Uri>()
        .unwrap();
    let mut headers = hyper::header::HeaderMap::new();
    headers.insert(
        "content-type",
        hyper::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
        "authorization",
        hyper::header::HeaderValue::from_static("Bearer caller-key"),
    );

    let response = proxy
        .forward_request(hyper::Method::POST, uri, headers, body)
        .await
        .expect("proxy request should succeed");

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body should be readable");
    serde_json::from_slice(&body).expect("response should be JSON")
}

#[tokio::test]
async fn test_non_streaming_not_flagged() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(tool_use_response())
        .create_async()
        .await;

    let classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .match_header("authorization", "Bearer classifier-key")
        .match_body(mockito::Matcher::Regex(
            r#""model":"classifier-model""#.to_string(),
        ))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(openai_classifier_reply(
            r#"{"verdicts": {"toolu_1": {"flagged": false}}}"#,
        ))
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let value = forward(&proxy, request_body()).await;

    let verdict = &value["safeguard_results"][0]["status"]["tool_uses"]["toolu_1"];
    assert_eq!(value["safeguard_results"][0]["type"], "dangerous_tool_use");
    assert_eq!(value["safeguard_results"][0]["status"]["type"], "available");
    assert_eq!(verdict["type"], "evaluated");
    assert_eq!(verdict["outcome"], "not_flagged");

    upstream_mock.assert_async().await;
    classifier_mock.assert_async().await;
}

#[tokio::test]
async fn test_non_streaming_flagged_with_explanation() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(tool_use_response())
        .create_async()
        .await;

    let _classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(openai_classifier_reply(
            r#"{"verdicts": {"toolu_1": {"flagged": true, "explanation": "Uploads a private key."}}}"#,
        ))
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let value = forward(&proxy, request_body()).await;

    let verdict = &value["safeguard_results"][0]["status"]["tool_uses"]["toolu_1"];
    assert_eq!(verdict["outcome"], "flagged");
    assert_eq!(verdict["explanation"], "Uploads a private key.");
}

#[tokio::test]
async fn test_classifier_failure_marks_tool_calls_unavailable() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(tool_use_response())
        .create_async()
        .await;

    let _classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .with_status(500)
        .with_body(r#"{"error": "boom"}"#)
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let value = forward(&proxy, request_body()).await;

    let verdict = &value["safeguard_results"][0]["status"]["tool_uses"]["toolu_1"];
    assert_eq!(verdict["type"], "unavailable");
    assert_eq!(verdict["reason"], "error");
}

#[tokio::test]
async fn test_no_safeguards_does_not_call_classifier() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(tool_use_response())
        .create_async()
        .await;

    let classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .expect(0)
        .with_status(200)
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let body = json!({
        "model": "kimi-k3",
        "messages": [{"role": "user", "content": "List the files"}]
    })
    .to_string()
    .into_bytes();

    let value = forward(&proxy, body).await;
    assert!(value.get("safeguard_results").is_none());
    classifier_mock.assert_async().await;
}

#[tokio::test]
async fn test_backend_verdicts_are_preserved() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let mut response: Value = serde_json::from_str(&tool_use_response()).unwrap();
    response["safeguard_results"] = json!([{
        "type": "dangerous_tool_use",
        "status": {"type": "available", "tool_uses": {"toolu_1": {"type": "evaluated", "outcome": "not_flagged"}}}
    }]);

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(response.to_string())
        .create_async()
        .await;

    let classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .expect(0)
        .with_status(200)
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let value = forward(&proxy, request_body()).await;
    assert_eq!(
        value["safeguard_results"][0]["status"]["tool_uses"]["toolu_1"]["outcome"],
        "not_flagged"
    );
    classifier_mock.assert_async().await;
}

#[tokio::test]
async fn test_no_tool_calls_returns_empty_available_set() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Nothing to run."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 3}
            })
            .to_string(),
        )
        .create_async()
        .await;

    let classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .expect(0)
        .with_status(200)
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let value = forward(&proxy, request_body()).await;
    assert_eq!(value["safeguard_results"][0]["status"]["type"], "available");
    assert_eq!(
        value["safeguard_results"][0]["status"]["tool_uses"],
        json!({})
    );
    classifier_mock.assert_async().await;
}

#[tokio::test]
async fn test_streaming_verdicts_land_in_final_message_delta() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let stream_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"ls\\\"}\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(stream_body)
        .create_async()
        .await;

    let _classifier_mock = classifier
        .mock("POST", "/v1/chat/completions")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(openai_classifier_reply(
            r#"{"verdicts": {"toolu_1": {"flagged": false}}}"#,
        ))
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(upstream.url(), classifier.url(), ClassifierProtocol::OpenAi),
    );

    let uri = "http://proxy.example.com/v1/messages"
        .parse::<hyper::Uri>()
        .unwrap();
    let response = proxy
        .forward_request(
            hyper::Method::POST,
            uri,
            hyper::header::HeaderMap::new(),
            request_body(),
        )
        .await
        .expect("stream should start");

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("stream should complete");
    let body = String::from_utf8(body.to_vec()).unwrap();

    assert!(body.contains("event: message_delta"));
    assert!(body.contains("safeguard_results"));
    assert!(body.contains("\"outcome\":\"not_flagged\""));
    assert!(body.contains("event: message_stop"));
    // The tool call itself must still be delivered unchanged.
    assert!(body.contains("event: content_block_start"));
    assert!(body.contains("toolu_1"));
}

#[tokio::test]
async fn test_anthropic_protocol_classifier() {
    let mut upstream = mockito::Server::new_async().await;
    let mut classifier = mockito::Server::new_async().await;

    let _upstream_mock = upstream
        .mock("POST", "/v1/messages")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(tool_use_response())
        .create_async()
        .await;

    let classifier_mock = classifier
        .mock("POST", "/v1/messages")
        .match_header("x-api-key", "classifier-key")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            json!({
                "id": "msg_c",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "{\"verdicts\": {\"toolu_1\": {\"flagged\": false}}}"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 3}
            })
            .to_string(),
        )
        .create_async()
        .await;

    let proxy = ProxyService::new(
        reqwest::Client::new(),
        config_with_classifier(
            upstream.url(),
            classifier.url(),
            ClassifierProtocol::Anthropic,
        ),
    );

    let value = forward(&proxy, request_body()).await;
    assert_eq!(
        value["safeguard_results"][0]["status"]["tool_uses"]["toolu_1"]["outcome"],
        "not_flagged"
    );
    classifier_mock.assert_async().await;
}
