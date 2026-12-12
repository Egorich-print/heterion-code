use super::*;
use serde_json::json;

#[test]
fn endpoint_allows_only_https_or_loopback_http() {
    for (base, expected) in [
        (
            "http://127.0.0.1:8000/v1",
            "http://127.0.0.1:8000/v1/chat/completions",
        ),
        (
            "http://[::1]:8000/v1/",
            "http://[::1]:8000/v1/chat/completions",
        ),
        (
            "http://localhost/v1",
            "http://localhost/v1/chat/completions",
        ),
        (
            "https://example.test/api/v1/",
            "https://example.test/api/v1/chat/completions",
        ),
    ] {
        assert_eq!(endpoint(base).unwrap().as_str(), expected);
    }
    for base in [
        "http://example.test/v1",
        "http://localhost.example.test/v1",
        "http://0.0.0.0/v1",
        "ftp://127.0.0.1/v1",
        "https://user:secret@example.test/v1",
        "https://example.test/v1?secret=yes",
        "https://example.test/v1#secret",
    ] {
        assert!(endpoint(base).is_err());
    }
}

#[test]
fn request_preserves_message_and_tool_order() {
    let messages = [
        json!({"role": "assistant", "tool_calls": [{"id": "call_a"}]}),
        json!({"role": "tool", "tool_call_id": "call_a", "content": "ok"}),
    ];
    let tools = [json!({"name": "second"}), json!({"name": "first"})];
    let request = Request {
        model: "local",
        messages: &messages,
        tools: Some(&tools),
        stream: true,
    };
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({"model": "local", "messages": messages, "tools": tools, "stream": true}),
    );
}

#[test]
fn sse_assembles_multiline_utf8_without_waiting_for_done() {
    let mut sse = Sse::default();
    let mut completion = Completion::default();
    // Feed one byte at a time (including inside UTF-8 and between CR/LF).
    let prefix = concat!(
        "\u{feff}: keepalive\r\n\r\n",
        "event: message\r\n",
        "data: {\"choices\":[\r\n",
        "data:{\"delta\":{\"content\":\"Привет\"}}]}\r\n",
    );
    for byte in prefix.bytes() {
        assert!(sse.push(byte).unwrap().is_none());
    }
    let data = sse.push(b'\r').unwrap().unwrap();
    assert_eq!(completion.push(&data).unwrap().as_deref(), Some("Привет"));
    let mut done = None;
    for byte in b"\ndata: [DONE]\n\n" {
        if let Some(data) = sse.push(*byte).unwrap() {
            done = Some(data);
        }
    }
    assert_eq!(done.as_deref(), Some(b"[DONE]".as_slice()));
    assert_eq!(completion.finish().unwrap().text, "Привет");
}

#[test]
fn assembles_interleaved_calls_by_index() {
    let mut completion = Completion::default();
    for delta in [
        br#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"search","arguments":"{\"q\":"}}]}}]}"#.as_slice(),
        br#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read_file","arguments":"{}"}},{"index":1,"id":"call_b","function":{"name":"search","arguments":"\"x\"}"}}]}}]}"#,
        br#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
    ] {
        assert!(completion.push(delta).unwrap().is_none());
    }
    let reply = completion.finish().unwrap();
    assert_eq!(reply.calls.len(), 2);
    assert_eq!(reply.calls[0].id, "call_a");
    assert_eq!(reply.calls[1].id, "call_b");
    assert_eq!(reply.calls[1].name, "search");
    assert_eq!(reply.calls[1].arguments, r#"{"q":"x"}"#);
}

#[test]
fn never_returns_the_batch_if_one_call_is_incomplete() {
    for (finish_reason, arguments) in [
        ("tool_calls", "{\"q\":"),
        ("tool_calls", "[]"),
        ("stop", "{}"),
    ] {
        let chunk = json!({"choices": [{
            "delta": {"tool_calls": [
                {"index": 0, "id": "call_a", "function": {"name": "search", "arguments": "{}"}},
                {"index": 1, "id": "call_b", "function": {"name": "search", "arguments": arguments}},
            ]},
            "finish_reason": finish_reason,
        }]});
        let mut completion = Completion::default();
        completion.push(chunk.to_string().as_bytes()).unwrap();
        assert!(completion.finish().is_err());
    }
    let mut completion = Completion::default();
    completion
        .push(br#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"id","function":{"name":"search","arguments":"{}"}}]}}]}"#)
        .unwrap();
    assert!(completion.finish().is_err());
}

#[test]
fn sse_bounds_frames_and_total_bytes_even_without_data() {
    let mut oversized = Sse::default();
    for _ in 0..MAX_FRAME {
        assert!(oversized.push(b':').unwrap().is_none());
    }
    assert_eq!(
        oversized.push(b'x'),
        Err("Provider SSE frame exceeds byte limit")
    );

    let mut almost_full = Sse {
        response_bytes: MAX_RESPONSE - 2,
        ..Sse::default()
    };
    assert!(almost_full.push(b'\r').unwrap().is_none());
    assert!(almost_full.push(b'\n').unwrap().is_none());
    assert_eq!(
        almost_full.push(b'\n'),
        Err("Provider response exceeds byte limit")
    );
}

#[test]
fn malformed_json_and_stream_errors_are_redacted() {
    let mut completion = Completion::default();
    assert_eq!(
        completion.push(b"not JSON: sentinel"),
        Err("Invalid provider SSE JSON")
    );
    assert_eq!(
        completion.push(br#"{"error":{"message":"sentinel"},"choices":[]}"#),
        Err("Provider sent a stream error"),
    );
}
