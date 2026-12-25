//! One worker owns the provider and all mutable turn state. No UI thread I/O.
use async_channel::{Receiver, Sender};
use hc_policy::{Decision, Policy};
use hc_protocol::{Event, FinishReason, Op};
use hc_provider::{Call, OpenAi};
use hc_tools::Tools;
use serde_json::{Value, json};
use std::{env, ffi::OsString, path::PathBuf, thread};
use tokio::sync::watch;

pub struct Config {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub root: PathBuf,
    pub policy: Policy,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| env::var_os(name))
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let optional = |name: &str| {
            lookup(name)
                .map(|s| s.into_string().map_err(|_| format!("Invalid {name}")))
                .transpose()
        };
        let required = |name: &str| {
            optional(name)?
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("Missing or empty {name}"))
        };
        let (base_url, model, api_key) = match optional("HC_PROVIDER")?.as_deref() {
            None | Some("openai-compatible") => (
                optional("HC_BASE_URL")?.unwrap_or_else(|| "http://127.0.0.1:8080/v1".into()),
                optional("HC_MODEL")?.unwrap_or_else(|| "local".into()),
                optional("HC_API_KEY")?.filter(|k| !k.is_empty()),
            ),
            Some("heterion-router") => {
                let port = match optional("HETERION_ROUTER_PORT")? {
                    None => 20128,
                    Some(port) => port
                        .parse::<u16>()
                        .ok()
                        .filter(|&n| n != 0 && port.bytes().all(|b| b.is_ascii_digit()))
                        .ok_or_else(|| "Invalid HETERION_ROUTER_PORT".to_owned())?,
                };
                (
                    format!("http://127.0.0.1:{port}/v1"),
                    required("HC_MODEL")?,
                    Some(required("HETERION_ROUTER_API_KEY")?),
                )
            }
            Some(_) => return Err("Unknown HC_PROVIDER".into()),
        };
        Ok(Self {
            base_url,
            model,
            api_key,
            root: lookup("HC_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".")),
            policy: optional("HC_POLICY")?
                .map(|s| serde_json::from_str(&s).map_err(|_| "Invalid HC_POLICY".to_owned()))
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

pub struct Session {
    pub ops: Sender<Op>,
    pub events: Receiver<Event>,
    pub worker: thread::JoinHandle<()>,
}

pub fn spawn(config: Config) -> std::io::Result<Session> {
    let (ops, rx) = async_channel::bounded(16);
    let (tx, events) = async_channel::bounded(128);
    let worker = thread::Builder::new()
        .name("hc-core".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(_) => {
                    let _ = tx.try_send(Event::Error {
                        message: "Cannot initialize runtime".into(),
                    });
                    return;
                }
            };
            runtime.block_on(async move {
                let setup = OpenAi::new(&config.base_url, &config.model, config.api_key).and_then(
                    |provider| {
                        Tools::new(config.root, config.policy).map(|tools| (provider, tools))
                    },
                );
                let mut channel = Channel { rx, tx, next_id: 0 };
                channel.run(setup).await;
            });
        })?;
    Ok(Session {
        ops,
        events,
        worker,
    })
}

struct Channel {
    rx: Receiver<Op>,
    tx: Sender<Event>,
    next_id: u64,
}

#[derive(Debug, PartialEq)]
enum Stop {
    Cancel,
    Shutdown,
    Failure(String),
}

impl Channel {
    async fn run(&mut self, setup: Result<(OpenAi, Tools), String>) {
        let mut turn = 0;
        let schemas = hc_tools::schemas();
        loop {
            let command = tokio::select! {
                _ = self.tx.closed() => return,
                op = self.rx.recv() => op,
            };
            let text = match command {
                Ok(Op::Submit { text }) => text,
                Ok(Op::Shutdown) | Err(_) => return,
                _ => continue,
            };
            turn += 1;
            let outcome = match (self.boundary(Event::TurnStarted { turn }).await, &setup) {
                (Err(Stop::Cancel), _) => Err(Stop::Cancel),
                (Err(_), _) => return,
                (Ok(()), Err(message)) => Err(Stop::Failure(message.clone())),
                (Ok(()), Ok((provider, tools))) => self.turn(text, provider, tools, &schemas).await,
            };
            let reason = match outcome {
                Ok(reason) => reason,
                Err(Stop::Cancel) => FinishReason::Cancelled,
                Err(Stop::Shutdown) => {
                    let _ = self.tx.try_send(Event::TurnFinished {
                        turn,
                        reason: FinishReason::Cancelled,
                    });
                    return;
                }
                Err(Stop::Failure(message)) => {
                    if self.boundary(Event::Error { message }).await.is_err() {
                        return;
                    }
                    FinishReason::Failed
                }
            };
            if self
                .boundary(Event::TurnFinished { turn, reason })
                .await
                .is_err()
            {
                return;
            }
        }
    }

    // Preserve event ordering even with a slow consumer. Shutdown must never
    // require draining a full queue, including when a terminal event is pending.
    async fn boundary(&self, event: Event) -> Result<(), Stop> {
        let cancellable = matches!(event, Event::TurnStarted { .. } | Event::ToolResult { .. });
        let mut outcome = Ok(());
        let send = self.tx.send(event);
        tokio::pin!(send);
        loop {
            tokio::select! {
                biased;
                res = &mut send => return res.map_err(|_|Stop::Shutdown).and(outcome),
                op = self.rx.recv() => match op {
                    Err(_) | Ok(Op::Shutdown) => return Err(Stop::Shutdown),
                    Ok(Op::Cancel) if cancellable => outcome = Err(Stop::Cancel),
                    _ => (),
                },
            }
        }
    }

    // An approval is valid only during the corresponding prompt. A busy
    // Submit is not queued as a second autonomous execution.
    async fn control(&self, pending: Option<u64>) -> Result<bool, Stop> {
        loop {
            tokio::select! {
                biased;
                _ = self.tx.closed() => return Err(Stop::Shutdown),
                op = self.rx.recv() => match op {
                    Ok(Op::Cancel) => return Err(Stop::Cancel),
                    Err(_) | Ok(Op::Shutdown) => return Err(Stop::Shutdown),
                    Ok(Op::Approve {call_id, allow}) if pending == Some(call_id) => return Ok(allow),
                    _ => continue,
                }
            }
        }
    }

    async fn wait<T>(&self, future: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::select! {
            biased;
            stop = self.control(None) => Err(stop.unwrap_err()),
            value = future => Ok(value),
        }
    }

    async fn emit(&self, event: Event) -> Result<(), Stop> {
        self.wait(self.tx.send(event))
            .await?
            .map_err(|_| Stop::Shutdown)
    }

    async fn turn(
        &mut self,
        text: String,
        provider: &OpenAi,
        tools: &Tools,
        schemas: &[Value],
    ) -> Result<FinishReason, Stop> {
        if text.trim().is_empty() || text.len() > 64 * 1024 {
            return Err(Stop::Failure(
                "Expected a non-empty prompt up to 64 KiB".into(),
            ));
        }
        let mut messages = vec![json!({"role":"user", "content":text})];
        let mut remaining = 32;
        for _ in 0..12 {
            let reply = self
                .wait(provider.stream(&messages, schemas, &self.tx))
                .await?
                .map_err(Stop::Failure)?;
            if reply.calls.is_empty() {
                return Ok(FinishReason::Done);
            }
            if reply.calls.len() > remaining {
                return Ok(FinishReason::Budget);
            }
            remaining -= reply.calls.len();
            let calls: Vec<_> = reply.calls.iter().map(|call| json!({
                "id":call.id, "type":"function", "function":{"name":call.name, "arguments":call.arguments}
            })).collect();
            messages.push(json!({"role":"assistant", "content":reply.text, "tool_calls":calls}));
            for call in &reply.calls {
                self.next_id += 1;
                let content = self.invoke(tools, call, self.next_id).await?;
                messages.push(json!({"role":"tool","tool_call_id":call.id,"content":content}));
            }
            if serde_json::to_vec(&messages).map_or(true, |bytes| bytes.len() > 2 * 1024 * 1024) {
                return Ok(FinishReason::Budget);
            }
        }
        Ok(FinishReason::Budget)
    }

    async fn invoke(&self, tools: &Tools, call: &Call, call_id: u64) -> Result<String, Stop> {
        let name = &call.name;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        self.emit(Event::ToolCall {
            call_id,
            name: name.clone(),
            args: args.clone(),
        })
        .await?;
        let denied = match tools.check(name, &args) {
            Decision::Deny(reason) => Some(reason),
            Decision::Allow => None,
            Decision::Ask => {
                self.emit(Event::ApprovalRequested { call_id }).await?;
                (!self.control(Some(call_id)).await?).then(|| "Denied by user".to_owned())
            }
        };
        if let Some(reason) = denied {
            let hint = "Use a permitted alternative or explain the limitation. Do not retry this operation.";
            let content = json!({"error":"ToolDenied", "reason":reason, "hint":hint}).to_string();
            self.emit(Event::ToolDenied {
                call_id,
                reason,
                hint: hint.into(),
            })
            .await?;
            return Ok(content);
        }
        let (cancel, token) = watch::channel(false);
        let work = tools.execute(name, &args, token);
        tokio::pin!(work);
        let (result, cancelled) = match self.wait(&mut work).await {
            Ok(result) => (result, false),
            Err(stop) => {
                // A rename can commit before the worker observes cancellation.
                cancel.send_replace(true);
                let result = work.await;
                if stop != Stop::Cancel || name != "write_file" || result.is_err() {
                    return Err(stop);
                }
                (result, true)
            }
        };
        let ok = result.is_ok();
        let content = result.unwrap_or_else(|message| json!({"error":message}).to_string());
        let event = Event::ToolResult {
            call_id,
            ok,
            preview: content.chars().take(240).collect(),
        };
        if ok && name == "write_file" {
            // A committed write must be visible before the terminal event.
            self.boundary(event).await?;
            if cancelled {
                return Err(Stop::Cancel);
            }
        } else {
            self.emit(event).await?;
        }
        Ok(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_lookup(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(*value))
        })
    }

    #[test]
    fn openai_compatible_keeps_defaults_and_overrides() {
        for vars in [&[][..], &[("HC_PROVIDER", "openai-compatible")][..]] {
            let config = config(vars).unwrap();
            assert_eq!(config.base_url, "http://127.0.0.1:8080/v1");
            assert_eq!(config.model, "local");
            assert!(config.api_key.is_none());
            assert_eq!(config.root, PathBuf::from("."));
        }
        let config = config(&[
            ("HC_PROVIDER", "openai-compatible"),
            ("HC_BASE_URL", "http://localhost:9000/v1"),
            ("HC_MODEL", "custom"),
            ("HC_API_KEY", "test-key"),
            ("HC_ROOT", "workspace"),
            ("HETERION_ROUTER_PORT", "ignored"),
        ])
        .unwrap();
        assert_eq!(config.base_url, "http://localhost:9000/v1");
        assert_eq!(config.model, "custom");
        assert!(config.api_key.as_deref() == Some("test-key"));
        assert_eq!(config.root, PathBuf::from("workspace"));
    }

    #[test]
    fn router_uses_only_its_endpoint_and_key() {
        let mut vars = vec![
            ("HC_PROVIDER", "heterion-router"),
            ("HC_MODEL", "vendor/model:tag"),
            ("HETERION_ROUTER_API_KEY", "router-test-key"),
            ("HC_BASE_URL", "http://localhost:9000/v1"),
            ("HC_API_KEY", "legacy-test-key"),
        ];
        let defaults = config(&vars).unwrap();
        assert_eq!(defaults.base_url, "http://127.0.0.1:20128/v1");
        assert_eq!(defaults.model, "vendor/model:tag");
        assert!(defaults.api_key.as_deref() == Some("router-test-key"));

        for (port, url) in [
            ("1", "http://127.0.0.1:1/v1"),
            ("65535", "http://127.0.0.1:65535/v1"),
        ] {
            vars.push(("HETERION_ROUTER_PORT", port));
            assert_eq!(config(&vars).unwrap().base_url, url);
            vars.pop();
        }
    }

    #[test]
    fn router_rejects_bad_ports_and_requires_its_own_key_and_model() {
        let provider = ("HC_PROVIDER", "heterion-router");
        let model = ("HC_MODEL", "some-model");
        let key = ("HETERION_ROUTER_API_KEY", "router-test-key");
        for port in ["", "0", "65536", "+1", "-1", " 1", "1 ", "1.5", "１２"] {
            assert_eq!(
                config(&[provider, model, key, ("HETERION_ROUTER_PORT", port)])
                    .err()
                    .as_deref(),
                Some("Invalid HETERION_ROUTER_PORT")
            );
        }
        for vars in [
            &[provider, model, ("HC_API_KEY", "legacy-test-key")][..],
            &[provider, model, ("HETERION_ROUTER_API_KEY", " ")][..],
        ] {
            assert_eq!(
                config(vars).err().as_deref(),
                Some("Missing or empty HETERION_ROUTER_API_KEY")
            );
        }
        for vars in [
            &[provider, key][..],
            &[provider, key, ("HC_MODEL", " ")][..],
        ] {
            assert_eq!(
                config(vars).err().as_deref(),
                Some("Missing or empty HC_MODEL")
            );
        }
    }

    #[test]
    fn unknown_provider_is_rejected_without_echoing_its_value() {
        assert_eq!(
            config(&[("HC_PROVIDER", "unrecognized")]).err().as_deref(),
            Some("Unknown HC_PROVIDER")
        );
    }

    #[tokio::test]
    async fn cancelled_write_reports_committed_file_even_when_queue_is_full() {
        use hc_policy::{Effect, Rule};
        use tokio::time::{Duration, timeout};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("result.txt");
        let policy = Policy(vec![Rule {
            tool: "write_file".into(),
            effect: Effect::Allow,
        }]);
        let tools = Tools::new(root.path().into(), policy).unwrap();
        let call = Call {
            id: "write-1".into(),
            name: "write_file".into(),
            arguments: json!({"path":"result.txt", "content":"42"}).to_string(),
        };
        let (ops, rx) = async_channel::bounded(1);
        let (tx, events) = async_channel::bounded(1);
        let channel = Channel { rx, tx, next_id: 0 };
        let invoke = channel.invoke(&tools, &call, 1);
        tokio::pin!(invoke);
        // ToolCall holds the only slot until the rename and Cancel have both occurred.
        timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut invoke => panic!("premature completion: {result:?}"),
                _ = async {
                    while !path.exists() {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    ops.try_send(Op::Cancel).unwrap();
                    while !ops.is_empty() {
                        tokio::task::yield_now().await;
                    }
                } => (),
            }
            assert_eq!(std::fs::read_to_string(path).unwrap(), "42");
            assert!(matches!(
                events.try_recv(),
                Ok(Event::ToolCall { call_id: 1, .. })
            ));
            assert_eq!(invoke.await, Err(Stop::Cancel));
            assert!(matches!(
                events.try_recv(),
                Ok(Event::ToolResult {
                    call_id: 1,
                    ok: true,
                    ..
                })
            ));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancellation_survives_backpressure_at_start() {
        let (ops, rx) = async_channel::bounded(1);
        let (tx, events) = async_channel::bounded(1);
        let channel = Channel { rx, tx, next_id: 0 };
        channel
            .tx
            .try_send(Event::TurnFinished {
                turn: 1,
                reason: FinishReason::Done,
            })
            .unwrap();
        ops.try_send(Op::Cancel).unwrap();
        let start = channel.boundary(Event::TurnStarted { turn: 2 });
        tokio::pin!(start);
        tokio::select! {
            biased;
            _ = &mut start => panic!("start must wait for space"),
            _ = std::future::ready(()) => {},
        }
        assert!(ops.is_empty());
        assert!(matches!(
            events.try_recv(),
            Ok(Event::TurnFinished { turn: 1, .. })
        ));
        assert_eq!(start.await, Err(Stop::Cancel));
        assert_eq!(events.try_recv().unwrap(), Event::TurnStarted { turn: 2 });
    }
}
