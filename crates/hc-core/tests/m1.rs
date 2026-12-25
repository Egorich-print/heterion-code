use hc_core::{Config, Session, spawn};
use hc_policy::{Effect, Policy, Rule};
use hc_protocol::{Event, FinishReason, Op};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tempfile::TempDir;

struct Reply {
    body: String,
    hold: bool,
}
struct Loopback {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    release: Option<std::sync::mpsc::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}
impl Loopback {
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let join = thread::spawn(move || {
            for reply in replies {
                let accept_deadline = Instant::now() + Duration::from_secs(3);
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < accept_deadline, "loopback accept timeout");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("loopback accept failed: {error}"),
                    }
                };
                let request = read_request(&mut stream);
                seen.lock().unwrap().push(request);
                if reply.hold {
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                    stream.flush().unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(3));
                } else {
                    let (status, body) = if let Some(body) = reply.body.strip_prefix("HTTP500:") {
                        ("500 Internal Server Error", body)
                    } else {
                        ("200 OK", reply.body.as_str())
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    for chunk in body.as_bytes().chunks(7) {
                        if stream.write_all(chunk).is_err() {
                            break;
                        }
                        let _ = stream.flush();
                    }
                }
            }
        });
        Self {
            url: format!("http://{addr}/v1"),
            requests,
            release: Some(release_tx),
            join: Some(join),
        }
    }
    fn captured(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
    fn release(&self) {
        if let Some(tx) = &self.release {
            let _ = tx.send(());
        }
    }
    fn finish(&mut self) {
        self.release();
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}
impl Drop for Loopback {
    fn drop(&mut self) {
        self.release();
        if let Some(join) = self.join.take() {
            // Explicit finish checks the server. Never panic again during unwinding.
            let _ = join.join();
        }
    }
}
fn read_request(stream: &mut TcpStream) -> Value {
    // Accepted sockets inherit O_NONBLOCK from the listener on macOS; restore
    // blocking I/O so SO_RCVTIMEO governs waiting for the client request body.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0; 1024];
    let header_end = loop {
        let n = stream.read(&mut buf).unwrap();
        assert_ne!(n, 0, "client closed before HTTP headers");
        bytes.extend_from_slice(&buf[..n]);
        if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while bytes.len() < header_end + length {
        let n = stream.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap()
}
fn tool_call(id: &str, name: &str, args: Value) -> String {
    format!(
        r#"data: {{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"id":"{id}","type":"function","function":{{"name":"{name}","arguments":{}}}}}]}},"finish_reason":"tool_calls"}}]}}

data: [DONE]

"#,
        json!(args.to_string())
    )
}
fn text_chunks(parts: &[&str]) -> String {
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        out.push_str(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":{}}},\"finish_reason\":null}}]}}\n\n",
            json!(part)
        ));
        if i + 1 == parts.len() {
            out.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
        }
    }
    out.push_str("data: [DONE]\n\n");
    out
}
fn text_reply(text: &str) -> String {
    text_chunks(&[text])
}
fn fixture_number() -> String {
    format!(
        "{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}
fn config(server: &Loopback, root: &TempDir, policy: Policy) -> Config {
    Config {
        base_url: server.url.clone(),
        model: "fixture-model".into(),
        api_key: None,
        root: root.path().into(),
        policy,
    }
}
fn next(session: &Session, timeout: Duration) -> Event {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(event) = session.events.try_recv() {
            return event;
        }
        assert!(Instant::now() < deadline, "event timeout");
        thread::sleep(Duration::from_millis(5));
    }
}
fn until_finished(session: &Session, turn: u64, timeout: Duration) -> Vec<Event> {
    let deadline = Instant::now() + timeout;
    let mut events = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = next(session, left);
        // Some callers already consumed the first turn's approval prompt.
        if turn > 1 && events.is_empty() {
            assert_eq!(event, Event::TurnStarted { turn });
        }
        let done = match event {
            Event::TurnStarted { turn: t } => {
                assert!(events.is_empty(), "duplicate start");
                assert_eq!(t, turn);
                false
            }
            Event::TurnFinished { turn: t, .. } => {
                assert_eq!(t, turn, "late or foreign terminal event");
                true
            }
            _ => false,
        };
        events.push(event);
        if done {
            return events;
        }
    }
}
fn assert_no_queued_events(session: &Session) {
    assert!(
        matches!(
            session.events.try_recv(),
            Err(async_channel::TryRecvError::Empty)
        ),
        "unexpected late event before Shutdown"
    );
}
fn send(session: &Session, op: Op) {
    session.ops.send_blocking(op).unwrap();
}
fn shutdown(session: Session) {
    let Session { events, worker, .. } = session;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "worker shutdown timed out");
        thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap();
    assert!(
        matches!(events.try_recv(), Err(async_channel::TryRecvError::Closed)),
        "unexpected queued or late event after Shutdown"
    );
}
fn finish(events: &[Event], turn: u64, reason: FinishReason) {
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::TurnFinished{turn:t,reason:r}if *t==turn&&*r==reason)),
        "unexpected events: {events:?}"
    );
}
fn tool_messages(request: &Value) -> Vec<&Value> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect()
}
fn deny_shell() -> Policy {
    Policy(vec![Rule {
        tool: "shell".into(),
        effect: Effect::Deny,
    }])
}

#[test]
fn fresh_search_then_read_returns_nonce_exactly_in_tool_messages_and_concatenated_tokens() {
    let number = fixture_number();
    let root = TempDir::new().unwrap();
    std::fs::write(
        root.path().join("fixture.txt"),
        format!("private marker: {number}\n"),
    )
    .unwrap();
    let mut server = Loopback::start(vec![
        Reply {
            body: tool_call("search-1", "search", json!({"query":"private marker"})),
            hold: false,
        },
        Reply {
            body: tool_call("read-1", "read_file", json!({"path":"fixture.txt"})),
            hold: false,
        },
        Reply {
            body: text_chunks(&[&number[..number.len() / 2], &number[number.len() / 2..]]),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, Policy::default())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "Find the private marker, read its value, and report it.".into(),
        },
    );
    let events = until_finished(&session, 1, Duration::from_secs(10));
    finish(&events, 1, FinishReason::Done);
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolCall{name,..}if name=="search"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolCall{name,..}if name=="read_file"))
    );
    let requests = server.captured();
    assert_eq!(requests.len(), 3);
    let messages = tool_messages(&requests[1]);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["tool_call_id"], "search-1");
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("fixture.txt")
    );
    let messages = tool_messages(&requests[2]);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["tool_call_id"], "search-1");
    assert_eq!(messages[1]["tool_call_id"], "read-1");
    let found_paths: Vec<String> =
        serde_json::from_str(messages[0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(found_paths, ["fixture.txt"]);
    let read = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_calls"][0]["id"] == "read-1")
        .unwrap();
    let function = &read["tool_calls"][0]["function"];
    assert_eq!(function["name"], "read_file");
    let read_args: Value = serde_json::from_str(function["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(read_args["path"], found_paths[0]);
    assert!(!requests[0].to_string().contains(&number));
    assert!(messages[1]["content"].as_str().unwrap().contains(&number));
    let tokens: String = events
        .iter()
        .filter_map(|e| {
            if let Event::Token { text } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        tokens, number,
        "token fragments must concatenate to the exact unseen nonce"
    );
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn denied_action_is_returned_to_model_and_next_turn_succeeds() {
    let root = TempDir::new().unwrap();
    let mut server = Loopback::start(vec![
        Reply {
            body: tool_call("shell-1", "shell", json!({"argv":["pwd"]})),
            hold: false,
        },
        Reply {
            body: text_reply("denied"),
            hold: false,
        },
        Reply {
            body: text_reply("recovered"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, deny_shell())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "Try the operation.".into(),
        },
    );
    let first = until_finished(&session, 1, Duration::from_secs(10));
    finish(&first, 1, FinishReason::Done);
    assert!(
        first
            .iter()
            .any(|e| matches!(e, Event::ToolDenied { call_id: 1, .. }))
    );
    let requests = server.captured();
    assert_eq!(requests.len(), 2);
    let msgs = tool_messages(&requests[1]);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["tool_call_id"], "shell-1");
    assert!(msgs[0]["content"].as_str().unwrap().contains("ToolDenied"));
    assert!(msgs[0]["content"].as_str().unwrap().contains("hint"));
    send(
        &session,
        Op::Submit {
            text: "Continue normally.".into(),
        },
    );
    let second = until_finished(&session, 2, Duration::from_secs(10));
    finish(&second, 2, FinishReason::Done);
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn approval_is_one_shot_stale_id_does_not_authorize_next_call_and_denial_continues() {
    let root = TempDir::new().unwrap();
    let policy = Policy(vec![Rule {
        tool: "shell".into(),
        effect: Effect::Ask,
    }]);
    let mut server = Loopback::start(vec![
        Reply {
            body: tool_call("ask-1", "shell", json!({"argv":["pwd"]})),
            hold: false,
        },
        Reply {
            body: tool_call("ask-2", "shell", json!({"argv":["pwd"]})),
            hold: false,
        },
        Reply {
            body: text_reply("continued after denial"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, policy)).unwrap();
    send(
        &session,
        Op::Submit {
            text: "Ask before each operation; continue after refusal.".into(),
        },
    );
    loop {
        if matches!(
            next(&session, Duration::from_secs(10)),
            Event::ApprovalRequested { call_id: 1 }
        ) {
            break;
        }
    }
    send(
        &session,
        Op::Approve {
            call_id: 1,
            allow: true,
        },
    );
    let mut before_second = Vec::new();
    loop {
        let event = next(&session, Duration::from_secs(10));
        before_second.push(event);
        if matches!(
            before_second.last(),
            Some(Event::ApprovalRequested { call_id: 2 })
        ) {
            break;
        }
    }
    send(
        &session,
        Op::Approve {
            call_id: 1,
            allow: true,
        },
    );
    send(
        &session,
        Op::Approve {
            call_id: 2,
            allow: false,
        },
    );
    let events = until_finished(&session, 1, Duration::from_secs(10));
    finish(&events, 1, FinishReason::Done);
    assert!(before_second.iter().any(|e| matches!(
        e,
        Event::ToolResult {
            call_id: 1,
            ok: true,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolDenied { call_id: 2, .. }))
    );
    let requests = server.captured();
    assert_eq!(
        requests.len(),
        3,
        "denial must be returned to the model for continuation"
    );
    let messages = tool_messages(&requests[2]);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["tool_call_id"], "ask-2");
    assert!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("ToolDenied")
    );
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn mismatched_approval_is_ignored_then_cancel_finishes_once() {
    let root = TempDir::new().unwrap();
    let mut server = Loopback::start(vec![Reply {
        body: tool_call("ask-1", "shell", json!({"argv":["pwd"]})),
        hold: false,
    }]);
    let session = spawn(config(&server, &root, Policy::default())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "Ask first.".into(),
        },
    );
    loop {
        if matches!(
            next(&session, Duration::from_secs(10)),
            Event::ApprovalRequested { call_id: 1 }
        ) {
            break;
        }
    }
    send(
        &session,
        Op::Approve {
            call_id: 99,
            allow: true,
        },
    );
    send(&session, Op::Cancel);
    let events = until_finished(&session, 1, Duration::from_secs(10));
    finish(&events, 1, FinishReason::Cancelled);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::TurnFinished { turn: 1, .. }))
            .count(),
        1
    );
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn cancel_during_open_sse_finishes_releases_server_then_next_turn_succeeds() {
    let root = TempDir::new().unwrap();
    let mut server = Loopback::start(vec![
        Reply {
            body: String::new(),
            hold: true,
        },
        Reply {
            body: text_reply("after cancel"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, Policy::default())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "wait for stream".into(),
        },
    );
    assert!(matches!(
        next(&session, Duration::from_secs(10)),
        Event::TurnStarted { turn: 1 }
    ));
    for _ in 0..200 {
        if !server.captured().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(server.captured().len(), 1);
    send(&session, Op::Cancel);
    let first = until_finished(&session, 1, Duration::from_secs(10));
    finish(&first, 1, FinishReason::Cancelled);
    assert_eq!(
        first
            .iter()
            .filter(|e| matches!(e, Event::TurnFinished { turn: 1, .. }))
            .count(),
        1
    );
    assert!(
        !first.iter().any(|e| matches!(e, Event::Token { .. })),
        "cancel before first token must emit no token"
    );
    assert_no_queued_events(&session);
    server.release();
    thread::sleep(Duration::from_millis(20));
    send(
        &session,
        Op::Submit {
            text: "second turn".into(),
        },
    );
    let second = until_finished(&session, 2, Duration::from_secs(10));
    finish(&second, 2, FinishReason::Done);
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn interrupted_sse_is_failed_not_done_and_following_turn_works() {
    let root = TempDir::new().unwrap();
    let partial = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_owned();
    let mut server = Loopback::start(vec![
        Reply {
            body: partial,
            hold: false,
        },
        Reply {
            body: text_reply("ok"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, Policy::default())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "break then recover".into(),
        },
    );
    let first = until_finished(&session, 1, Duration::from_secs(10));
    finish(&first, 1, FinishReason::Failed);
    assert_eq!(
        first
            .iter()
            .filter(|e| matches!(e, Event::TurnFinished { turn: 1, .. }))
            .count(),
        1
    );
    assert_no_queued_events(&session);
    assert!(first.iter().any(|e| matches!(e, Event::Error { .. })));
    send(
        &session,
        Op::Submit {
            text: "next".into(),
        },
    );
    let second = until_finished(&session, 2, Duration::from_secs(10));
    finish(&second, 2, FinishReason::Done);
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn http_error_hides_response_body_and_next_turn_succeeds() {
    let root = TempDir::new().unwrap();
    let mut server = Loopback::start(vec![
        Reply {
            body: "HTTP500:secret-provider-response".into(),
            hold: false,
        },
        Reply {
            body: text_reply("recovered"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, Policy::default())).unwrap();
    send(
        &session,
        Op::Submit {
            text: "trigger http error".into(),
        },
    );
    let first = until_finished(&session, 1, Duration::from_secs(10));
    finish(&first, 1, FinishReason::Failed);
    assert_eq!(
        first
            .iter()
            .filter(|e| matches!(e, Event::TurnFinished { turn: 1, .. }))
            .count(),
        1
    );
    let errors: Vec<_> = first
        .iter()
        .filter_map(|e| {
            if let Event::Error { message } = e {
                Some(message)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(
        !errors[0].contains("secret-provider-response"),
        "HTTP body leaked: {errors:?}"
    );
    assert!(
        !errors[0].contains("secret"),
        "response body leaked: {errors:?}"
    );
    send(
        &session,
        Op::Submit {
            text: "next".into(),
        },
    );
    let second = until_finished(&session, 2, Duration::from_secs(10));
    finish(&second, 2, FinishReason::Done);
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
fn cancel_during_approved_shell_sleep_finishes_once_and_worker_recovers() {
    let root = TempDir::new().unwrap();
    let policy = Policy(vec![Rule {
        tool: "shell".into(),
        effect: Effect::Ask,
    }]);
    let mut server = Loopback::start(vec![
        Reply {
            body: tool_call("sleep-1", "shell", json!({"argv":["sleep", "5"]})),
            hold: false,
        },
        Reply {
            body: text_reply("recovered"),
            hold: false,
        },
    ]);
    let session = spawn(config(&server, &root, policy)).unwrap();
    send(
        &session,
        Op::Submit {
            text: "run sleep".into(),
        },
    );
    loop {
        if matches!(
            next(&session, Duration::from_secs(10)),
            Event::ApprovalRequested { call_id: 1 }
        ) {
            break;
        }
    }
    send(
        &session,
        Op::Approve {
            call_id: 1,
            allow: true,
        },
    );
    // Approval is followed by execution; wait briefly before cancelling to exercise process cleanup.
    thread::sleep(Duration::from_millis(100));
    send(&session, Op::Cancel);
    let cancelled = until_finished(&session, 1, Duration::from_secs(10));
    finish(&cancelled, 1, FinishReason::Cancelled);
    assert_eq!(
        cancelled
            .iter()
            .filter(|e| matches!(e, Event::TurnFinished { turn: 1, .. }))
            .count(),
        1
    );
    assert!(
        !cancelled
            .iter()
            .any(|e| matches!(e, Event::ToolResult { .. }))
    );
    send(
        &session,
        Op::Submit {
            text: "next".into(),
        },
    );
    let recovered = until_finished(&session, 2, Duration::from_secs(10));
    finish(&recovered, 2, FinishReason::Done);
    send(&session, Op::Shutdown);
    shutdown(session);
    server.finish();
}

#[test]
#[ignore = "requires an explicitly configured local loopback model"]
fn live_loopback_model_uses_fresh_synthetic_fixture() {
    let mut config = Config::from_env().expect("valid local provider configuration");
    let port = config
        .base_url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|url| url.strip_suffix("/v1"))
        .and_then(|port| port.parse::<u16>().ok());
    assert!(
        port.is_some_and(|p| p != 0),
        "live test requires an explicit IPv4 loopback port"
    );
    assert!(
        std::env::var("HC_MODEL").is_ok_and(|id| !id.trim().is_empty()),
        "explicit HC_MODEL required"
    );
    let number = fixture_number();
    let root = TempDir::new().unwrap();
    std::fs::write(
        root.path().join("live-fixture.txt"),
        format!("const SYNTHETIC_MARKER: u64 = {number};\n"),
    )
    .unwrap();
    config.root = root.path().into();
    config.policy = Policy::default();
    config.policy.0.extend([
        Rule {
            tool: "shell".into(),
            effect: Effect::Deny,
        },
        Rule {
            tool: "write_file".into(),
            effect: Effect::Deny,
        },
    ]);
    let session = spawn(config).unwrap();
    send(
        &session,
        Op::Submit {
            text: "Use search for SYNTHETIC_MARKER, then read_file on the matching file. Return only the decimal value of the symbol, without formatting.".into(),
        },
    );
    let events = until_finished(&session, 1, Duration::from_secs(300));
    finish(&events, 1, FinishReason::Done);
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolCall{name,..}if name=="search"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e,Event::ToolCall{name,..}if name=="read_file"))
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult {
                call_id,
                ok,
                preview,
            } => Some((*call_id, *ok, preview.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        results.len(),
        2,
        "expected exactly search and read results: {events:?}"
    );
    assert_eq!(results[0].0, 1, "search result must be first: {results:?}");
    assert_eq!(
        results[1].0, 2,
        "read_file result must be second: {results:?}"
    );
    assert!(
        results[0].1 && results[1].1,
        "both tools must succeed: {results:?}"
    );
    assert!(
        results[0].2.contains("live-fixture.txt"),
        "search result must identify the fixture path"
    );
    assert!(
        results[1].2.contains(&number),
        "read result must contain the fixture nonce"
    );
    assert!(
        matches!(
            events.iter().filter(|e| matches!(e, Event::ToolCall { .. })).collect::<Vec<_>>().as_slice(),
            [Event::ToolCall { call_id: 1, name: first, .. }, Event::ToolCall { call_id: 2, name: second, .. }]
                if first == "search" && second == "read_file"
        ),
        "tools must run sequentially as search then read_file: {events:?}"
    );
    let tokens: String = events
        .iter()
        .filter_map(|e| {
            if let Event::Token { text } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        tokens, number,
        "final model answer must contain only the exact number"
    );
    send(&session, Op::Shutdown);
    shutdown(session);
}
