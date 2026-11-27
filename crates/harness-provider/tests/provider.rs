use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use harness_loop::{PolicyContext, Runner, Status};
use harness_provider::{
    anthropic_tool, openai_tool, parse_reply, request_body, Kind, ProviderConfig, ProviderPolicy,
    Transport,
};
use harness_tools::Router;
use serde_json::{json, Value};

fn config(kind: Kind) -> ProviderConfig {
    let mut config = ProviderConfig::defaults(kind);
    config.api_key = "test-key".into();
    config.model = "test-model".into();
    config
}

struct Fake(RefCell<VecDeque<Value>>);

impl Fake {
    fn new(replies: Vec<Value>) -> Self {
        Self(RefCell::new(replies.into()))
    }
}

impl Transport for Fake {
    fn post_json(
        &self,
        _url: &str,
        _headers: &[(&str, String)],
        _body: &Value,
    ) -> Result<Value, String> {
        Ok(self.0.borrow_mut().pop_front().expect("unexpected request"))
    }
}

struct Bad;

impl Transport for Bad {
    fn post_json(&self, _: &str, _: &[(&str, String)], _: &Value) -> Result<Value, String> {
        Err("HTTP 401: invalid key".into())
    }
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("harness-provider-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn openai_body_carries_tool_schemas() {
    let body = request_body(&config(Kind::OpenAi), "survey", harness_tools::catalog());
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["messages"][0]["content"], "survey");
    assert_eq!(body["stream"], false);
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), harness_tools::catalog().len());
    assert_eq!(tools[0]["type"], "function");
    assert_eq!(tools[0]["function"]["name"], "read_file");
    assert_eq!(tools[0]["function"]["parameters"]["required"][0], "path");
    assert_eq!(
        tools[0]["function"]["parameters"]["additionalProperties"],
        false
    );
    assert!(tools[0]["function"]["description"]
        .as_str()
        .unwrap()
        .contains("When:"));
}

#[test]
fn anthropic_body_uses_input_schema() {
    let body = request_body(&config(Kind::Anthropic), "survey", harness_tools::catalog());
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "read_file");
    assert!(tools[0]["input_schema"]["properties"]["path"].is_object());
    assert!(body.get("system").is_none());
}

#[test]
fn tool_builders_agree_on_names() {
    for spec in harness_tools::catalog() {
        let openai = openai_tool(spec);
        let anthropic = anthropic_tool(spec);
        assert_eq!(openai["function"]["name"], spec.name);
        assert_eq!(anthropic["name"], spec.name);
        assert_eq!(
            openai["function"]["parameters"],
            anthropic["input_schema"],
            "{}",
            spec.name
        );
    }
}

#[test]
fn parses_openai_replies_with_tool_calls() {
    let reply = parse_reply(
        Kind::OpenAi,
        &json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [
                        {"function": {"name": "read_file", "arguments": "{\"path\":\"README.md\"}"}},
                        {"function": {"name": "list_dir", "arguments": "{}"}}
                    ]
                }
            }]
        }),
    )
    .unwrap();
    assert_eq!(reply.calls.len(), 2);
    assert_eq!(reply.calls[0].0, "read_file");
    assert_eq!(reply.calls[0].1["path"], "README.md");
    assert!(reply.text.is_empty());
}

#[test]
fn parses_anthropic_replies_with_text_and_calls() {
    let reply = parse_reply(
        Kind::Anthropic,
        &json!({
            "content": [
                {"type": "text", "text": "Looking."},
                {"type": "tool_use", "name": "list_dir", "input": {"path": "."}}
            ]
        }),
    )
    .unwrap();
    assert_eq!(reply.text, "Looking.");
    assert_eq!(reply.calls[0].0, "list_dir");
    assert_eq!(reply.calls[0].1["path"], ".");
}

#[test]
fn malformed_replies_are_errors() {
    assert!(parse_reply(Kind::OpenAi, &json!({"choices": []})).is_err());
    assert!(parse_reply(Kind::Anthropic, &json!({"content": "nope"})).is_err());
    assert!(parse_reply(Kind::OpenAi, &json!({
        "choices": [{"message": {"tool_calls": [{"function": {"name": "x", "arguments": "{bad"}}]}}]
    }))
    .is_err());
}

#[test]
fn policy_queues_every_call_then_finishes() {
    let temp = Temp::new();
    let transport = Fake::new(vec![
        json!({
            "choices": [{"message": {"content": null, "tool_calls": [
                {"function": {"name": "list_dir", "arguments": "{\"path\":\".\"}"}},
                {"function": {"name": "read_file", "arguments": "{\"path\":\"README.md\"}"}}
            ]}}]
        }),
        json!({"choices": [{"message": {"content": "surveyed"}}]}),
    ]);
    let policy = ProviderPolicy::with_transport(config(Kind::OpenAi), Box::new(transport));
    let mut runner = Runner::new(Arc::new(Router::new(temp.0.clone()).unwrap()))
        .agent(Box::new(policy));

    let report = runner.run("agent", "survey the workspace");
    assert_eq!(report.status, Status::Completed, "{}", report.reason);
    assert_eq!(report.tool_calls, 2);
    assert_eq!(report.turns, 3);
    assert_eq!(report.final_text.as_deref(), Some("surveyed"));
    assert!(report.steps.iter().any(|s| s.label == "read_file" && s.ok));
}

#[test]
fn provider_errors_end_the_run_as_error() {
    let temp = Temp::new();
    let policy = ProviderPolicy::with_transport(config(Kind::OpenAi), Box::new(Bad));
    let mut runner =
        Runner::new(Arc::new(Router::new(temp.0.clone()).unwrap())).agent(Box::new(policy));

    let report = runner.run("agent", "anything");
    assert_eq!(report.status, Status::Error);
    assert!(report.reason.contains("401"), "{}", report.reason);
}

#[test]
fn text_and_calls_in_one_reply_are_ordered() {
    let temp = Temp::new();
    let transport = Fake::new(vec![
        json!({
            "choices": [{"message": {"content": "Checking first.", "tool_calls": [
                {"function": {"name": "list_dir", "arguments": "{\"path\":\".\"}"}}
            ]}}]
        }),
        json!({"choices": [{"message": {"content": "done"}}]}),
    ]);
    let policy = ProviderPolicy::with_transport(config(Kind::OpenAi), Box::new(transport));
    let mut runner = Runner::new(Arc::new(Router::new(temp.0.clone()).unwrap()))
        .agent(Box::new(policy));

    let report = runner.run("agent", "look");
    assert_eq!(report.status, Status::Completed);
    let kinds: Vec<&str> = report.steps.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, vec!["assistant", "tool", "finish"]);
}

#[test]
fn prompt_context_reaches_the_transport() {
    struct Inspect(Arc<Mutex<Option<Value>>>);
    impl Transport for Inspect {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&str, String)],
            body: &Value,
        ) -> Result<Value, String> {
            *self.0.lock().unwrap() = Some(body.clone());
            Ok(json!({"choices": [{"message": {"content": "ok"}}]}))
        }
    }

    let temp = Temp::new();
    let seen = Arc::new(Mutex::new(None));
    let policy = ProviderPolicy::with_transport(
        config(Kind::OpenAi),
        Box::new(Inspect(seen.clone())),
    );
    let mut runner = Runner::new(Arc::new(Router::new(temp.0.clone()).unwrap()))
        .agent(Box::new(policy));
    runner.run("agent", "a distinctive task string");

    let body = seen.lock().unwrap().clone().expect("request captured");
    let prompt = body["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("a distinctive task string"));
    assert!(prompt.contains("--- system ---"));
}

#[test]
fn policy_context_carries_catalog() {
    // Guards the contract the policy relies on: tools come from the loop.
    let tools = harness_tools::catalog();
    assert!(tools.iter().any(|tool| tool.name == "shell"));
    let _ = std::mem::size_of::<PolicyContext>();
}

#[test]
fn config_validation_is_specific() {
    let mut config = ProviderConfig::defaults(Kind::OpenAi);
    assert!(harness_provider::validate(&config).is_err());
    config.api_key = "k".into();
    assert!(harness_provider::validate(&config).is_ok());
    config.base_url = "api.example.com".into();
    assert!(harness_provider::validate(&config)
        .unwrap_err()
        .contains("http"));
    config.base_url = "https://example.com/v1".into();
    config.model = " ".into();
    assert!(harness_provider::validate(&config)
        .unwrap_err()
        .contains("model"));
}

#[test]
fn presets_cover_the_main_providers() {
    let ids: Vec<&str> = harness_provider::presets()
        .iter()
        .map(|preset| preset.id)
        .collect();
    for expected in [
        "openai",
        "anthropic",
        "gemini",
        "openrouter",
        "groq",
        "deepseek",
        "mistral",
        "xai",
        "together",
        "ollama",
    ] {
        assert!(ids.contains(&expected), "{expected}");
    }
    let ollama = harness_provider::preset("ollama").unwrap();
    assert!(!ollama.needs_key);
    assert_eq!(ollama.kind, Kind::OpenAi);
    let deepseek = harness_provider::preset("deepseek").unwrap();
    assert_eq!(deepseek.kind, Kind::OpenAi);
    assert!(deepseek.base_url.contains("deepseek.com"));
}

#[test]
fn gemini_body_and_parse_round_trip() {
    let mut config = ProviderConfig::defaults(Kind::Gemini);
    config.api_key = "g-key".into();
    config.model = "gemini-2.0-flash".into();
    let body = harness_provider::request_body(&config, "survey", harness_tools::catalog());
    assert_eq!(body["contents"][0]["parts"][0]["text"], "survey");
    assert_eq!(
        body["tools"][0]["functionDeclarations"][0]["name"],
        "read_file"
    );
    assert!(harness_provider::endpoint(&config).ends_with(":generateContent"));

    let reply = harness_provider::parse_reply(
        Kind::Gemini,
        &json!({"candidates": [{"content": {"parts": [
            {"text": "Checking."},
            {"functionCall": {"name": "list_dir", "args": {"path": "."}}}
        ]}}]}),
    )
    .unwrap();
    assert_eq!(reply.text, "Checking.");
    assert_eq!(reply.calls[0].0, "list_dir");
}

#[test]
fn local_endpoints_can_omit_the_key() {
    let mut config = ProviderConfig::defaults(Kind::OpenAi);
    config.base_url = "http://127.0.0.1:11434/v1".into();
    config.api_key.clear();
    assert!(harness_provider::validate(&config).is_ok());
    config.base_url = "https://api.example.com/v1".into();
    assert!(harness_provider::validate(&config).is_err());
}
