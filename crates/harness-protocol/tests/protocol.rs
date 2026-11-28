//! HMP contracts: handshake, catalog, calls, every error code, framing limits,
//! cancellation, and the real stdio path through a spawned child.

use std::io::Cursor;
use std::time::Duration;

use harness_protocol::echo::EchoProvider;
use harness_protocol::{error_codes, parse_line, serve, to_line, Frame, RequestId, ToolClient};
use serde_json::{json, Value};

fn line(frame: Frame) -> String {
    let mut text = to_line(&frame);
    text.push('\n');
    text
}

fn request(id: i64, method: &str, params: Value) -> Frame {
    Frame::Request {
        id: RequestId::Num(id),
        method: method.into(),
        params: Some(params),
    }
}

fn initialize(id: i64) -> Frame {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "clientInfo": { "name": "test", "version": "0.1.0" }
        }),
    )
}

fn run_bytes(input: Vec<u8>) -> Vec<Frame> {
    let mut provider = EchoProvider;
    let mut output = Vec::new();
    serve(&mut provider, Cursor::new(input), &mut output).expect("serve");
    String::from_utf8(output)
        .expect("utf-8")
        .lines()
        .map(|line| parse_line(line).expect("server emitted a valid frame"))
        .collect()
}

fn run(lines: Vec<Frame>) -> Vec<Frame> {
    run_bytes(lines.into_iter().map(line).collect::<String>().into_bytes())
}

fn response(frame: &Frame) -> (RequestId, Value) {
    match frame {
        Frame::Response { id, result } => (id.clone(), result.clone()),
        other => panic!("expected a response, got {other:?}"),
    }
}

fn error_code(frame: &Frame) -> i32 {
    match frame {
        Frame::Error { error, .. } => error.code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn handshake_echoes_the_client_version_and_reports_the_extension() {
    let frames = run(vec![initialize(1)]);
    assert_eq!(frames.len(), 1);
    let (id, result) = response(&frames[0]);
    assert_eq!(id, RequestId::Num(1));
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["extension"], "hmp/1.0");
    assert_eq!(result["serverInfo"]["name"], "hmp-tool-server");
    assert_eq!(result["capabilities"]["tools"]["cancel"], true);
    assert_eq!(result["sideEffects"].as_array().unwrap().len(), 2);
}

#[test]
fn tools_list_returns_the_catalog() {
    let frames = run(vec![initialize(1), request(2, "tools/list", json!({}))]);
    let (_, result) = response(&frames[1]);
    let tools = result["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, vec!["echo", "fail"]);
    assert_eq!(
        tools[0]["inputSchema"]["required"],
        json!(["text"]),
        "the descriptor carries its own schema"
    );
}

#[test]
fn call_echo_returns_text_and_a_tool_level_failure_is_iserror() {
    let frames = run(vec![
        initialize(1),
        request(
            2,
            "tools/call",
            json!({ "name": "echo", "arguments": { "text": "hello" } }),
        ),
        request(3, "tools/call", json!({ "name": "fail", "arguments": {} })),
    ]);
    let (_, ok) = response(&frames[1]);
    assert_eq!(ok["content"][0]["type"], "text");
    assert_eq!(ok["content"][0]["text"], "hello");
    assert_eq!(ok["isError"], false);
    assert_eq!(ok["_meta"]["harness"]["sandboxed"], false);

    let (_, failed) = response(&frames[2]);
    assert_eq!(failed["isError"], true);
    assert_eq!(failed["structuredContent"]["failed"], true);
}

#[test]
fn call_before_initialize_is_rejected() {
    let frames = run(vec![request(
        1,
        "tools/call",
        json!({ "name": "echo", "arguments": { "text": "x" } }),
    )]);
    assert_eq!(error_code(&frames[0]), error_codes::NOT_INITIALIZED);
}

#[test]
fn unknown_method_and_tool_and_arguments_have_distinct_codes() {
    let frames = run(vec![
        initialize(1),
        request(2, "tools/nope", json!({})),
        request(3, "tools/call", json!({ "name": "nope", "arguments": {} })),
        request(
            4,
            "tools/call",
            json!({ "name": "echo", "arguments": { "text": 5 } }),
        ),
    ]);
    assert_eq!(error_code(&frames[1]), error_codes::METHOD_NOT_FOUND);
    assert_eq!(error_code(&frames[2]), error_codes::TOOL_NOT_FOUND);
    assert_eq!(error_code(&frames[3]), error_codes::INVALID_ARGUMENTS);
    match &frames[3] {
        Frame::Error { error, .. } => {
            let detail = error.data.as_ref().unwrap()["detail"].as_array().unwrap();
            assert_eq!(detail[0]["keyword"], "type");
            assert_eq!(detail[0]["pointer"], "/text");
        }
        _ => unreachable!(),
    }
}

#[test]
fn nine_mebibytes_is_rejected_without_losing_the_next_frame() {
    let mut input = vec![b'x'; 9 * 1024 * 1024];
    input.push(b'\n');
    input.extend_from_slice(line(initialize(1)).as_bytes());
    let frames = run_bytes(input);
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(error_code(&frames[0]), error_codes::INVALID_REQUEST);
    let (id, _) = response(&frames[1]);
    assert_eq!(id, RequestId::Num(1));
}

#[test]
fn malformed_json_is_a_parse_error() {
    let frames = run_bytes(b"{not json}\n".to_vec());
    assert_eq!(error_code(&frames[0]), error_codes::PARSE);
}

#[test]
fn notifications_never_get_replies_and_cancel_the_next_request() {
    let silent = run(vec![Frame::Notification {
        method: "notifications/cancelled".into(),
        params: Some(json!({ "requestId": 7 })),
    }]);
    assert!(silent.is_empty(), "{silent:?}");

    let frames = run(vec![
        initialize(1),
        Frame::Notification {
            method: "notifications/cancelled".into(),
            params: Some(json!({ "requestId": 7 })),
        },
        request(
            7,
            "tools/call",
            json!({ "name": "echo", "arguments": { "text": "x" } }),
        ),
    ]);
    assert_eq!(error_code(&frames[1]), error_codes::CANCELLED);
}

#[test]
fn child_process_speaks_the_protocol_and_is_reaped_on_drop() {
    let program = env!("CARGO_BIN_EXE_hmp-echo");
    let mut client = ToolClient::spawn(program, &[], &[]).expect("spawn");
    let pid = client.pid();

    let info = client.initialize().expect("initialize");
    assert_eq!(info.extension, "hmp/1.0");
    assert_eq!(info.protocol_version, "2025-06-18");

    let tools = client.list_tools().expect("list").tools;
    assert_eq!(tools.len(), 2);

    let result = client
        .call(
            "echo",
            json!({ "text": "over stdio" }),
            None,
            Duration::from_secs(5),
        )
        .expect("call");
    assert!(!result.is_error);
    assert!(matches!(
        &result.content[0],
        harness_schema::ContentBlock::Text { text } if text == "over stdio"
    ));

    drop(client);
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} survived Drop"
    );
}
