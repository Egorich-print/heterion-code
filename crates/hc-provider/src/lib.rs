//! One OpenAI-compatible Chat Completions SSE request. The caller owns history,
//! tool execution, and the round budget; dropping the future cancels the request.

use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use async_channel::Sender;
use hc_protocol::Event;
use reqwest::{
    Client, Url,
    header::{ACCEPT, AUTHORIZATION, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_FRAME: usize = 256 * 1024;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_CALLS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(120);

pub struct OpenAi {
    client: Client,
    endpoint: Url,
    model: String,
    authorization: Option<HeaderValue>,
}

#[derive(Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
}

#[derive(Default)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl OpenAi {
    pub fn new(base_url: &str, model: &str, api_key: Option<String>) -> Result<Self, String> {
        let endpoint = endpoint(base_url)?;
        if model.trim().is_empty() {
            return Err("Provider model is empty".into());
        }
        let authorization = api_key
            .map(|key| {
                let mut header = HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| "Invalid provider API key")?;
                header.set_sensitive(true);
                Ok::<_, &str>(header)
            })
            .transpose()?;
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            // Resolve the only allowed plaintext hostname without consulting DNS.
            .resolve_to_addrs(
                "localhost",
                &[
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
                ],
            )
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| "Failed to create provider HTTP client")?;
        Ok(Self {
            client,
            endpoint,
            model: model.into(),
            authorization,
        })
    }

    pub async fn stream(
        &self,
        messages: &[Value],
        tools: &[Value],
        out: &Sender<Event>,
    ) -> Result<Reply, String> {
        tokio::time::timeout(TIMEOUT, self.request(messages, tools, out))
            .await
            .map_err(|_| "Provider request timed out".to_string())?
    }

    async fn request(
        &self,
        messages: &[Value],
        tools: &[Value],
        out: &Sender<Event>,
    ) -> Result<Reply, String> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, "text/event-stream")
            .json(&Request {
                model: &self.model,
                messages,
                tools: (!tools.is_empty()).then_some(tools),
                stream: true,
            });
        if let Some(value) = &self.authorization {
            request = request.header(AUTHORIZATION, value.clone());
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "Provider HTTP request failed")?;
        if !response.status().is_success() {
            return Err(format!(
                "Provider HTTP status {}",
                response.status().as_u16()
            ));
        }

        let mut sse = Sse::default();
        let mut completion = Completion::default();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Provider stream read failed")?
        {
            for &byte in chunk.iter() {
                let Some(data) = sse.push(byte)? else {
                    continue;
                };
                if data.as_slice() == b"[DONE]" {
                    return completion.finish().map_err(str::to_owned);
                }
                if let Some(text) = completion.push(&data)? {
                    out.send(Event::Token { text })
                        .await
                        .map_err(|_| "Provider event channel closed")?;
                }
            }
        }
        Err("Provider stream ended without [DONE]".into())
    }
}

fn endpoint(base_url: &str) -> Result<Url, &'static str> {
    let mut url = Url::parse(base_url).map_err(|_| "Invalid provider base URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Provider base URL must not contain credentials, query, or fragment");
    }
    let host = url.host_str().ok_or("Provider base URL has no host")?;
    let ip = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let loopback = host == "localhost" || ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err("Provider requires HTTPS or loopback HTTP"),
    }
    url.path_segments_mut()
        .map_err(|_| "Invalid provider base URL path")?
        .pop_if_empty()
        .extend(["chat", "completions"]);
    Ok(url)
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    messages: &'a [Value],
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a [Value]>,
    stream: bool,
}

#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    frame_bytes: usize,
    response_bytes: usize,
    skip_lf: bool,
    started: bool,
}

impl Sse {
    fn push(&mut self, byte: u8) -> Result<Option<Vec<u8>>, &'static str> {
        self.response_bytes += 1;
        if self.response_bytes > MAX_RESPONSE {
            return Err("Provider response exceeds byte limit");
        }
        if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
            return Ok(None);
        }
        self.frame_bytes += 1;
        if self.frame_bytes > MAX_FRAME {
            return Err("Provider SSE frame exceeds byte limit");
        }
        if !matches!(byte, b'\n' | b'\r') {
            self.line.push(byte);
            return Ok(None);
        }
        self.skip_lf = byte == b'\r';
        let mut line = self.line.as_slice();
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        let mut frame = None;
        if line.is_empty() {
            self.frame_bytes = 0;
            if self.data.pop().is_some() {
                frame = Some(std::mem::take(&mut self.data));
            }
        } else if let Some(value) = line
            .strip_prefix(b"data:")
            .or_else(|| (line == b"data").then_some(&[][..]))
        {
            self.data
                .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
            self.data.push(b'\n');
        }
        self.line.clear();
        Ok(frame)
    }
}

#[derive(Deserialize)]
struct Chunk {
    choices: Option<Vec<Choice>>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Choice {
    index: Option<usize>,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
struct CallDelta {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(PartialEq, Eq)]
enum Finish {
    Stop,
    ToolCalls,
}

#[derive(Default)]
struct Completion {
    text: String,
    calls: BTreeMap<usize, Call>,
    finish: Option<Finish>,
}

impl Completion {
    fn push(&mut self, data: &[u8]) -> Result<Option<String>, &'static str> {
        let chunk: Chunk = serde_json::from_slice(data).map_err(|_| "Invalid provider SSE JSON")?;
        if chunk.error.is_some() {
            return Err("Provider sent a stream error");
        }
        let mut choices = chunk
            .choices
            .ok_or("Provider SSE JSON lacks choices")?
            .into_iter();
        let Some(choice) = choices.next() else {
            return Ok(None);
        };
        if choices.next().is_some() || choice.index.unwrap_or(0) != 0 || self.finish.is_some() {
            return Err("Unexpected provider choice");
        }
        self.finish = match choice.finish_reason.as_deref() {
            None => None,
            Some("stop") => Some(Finish::Stop),
            Some("tool_calls") => Some(Finish::ToolCalls),
            Some(_) => return Err("Provider did not complete the response"),
        };
        let Delta {
            content,
            tool_calls,
        } = choice.delta.unwrap_or_default();
        for part in tool_calls.into_iter().flatten() {
            if part.index >= MAX_CALLS
                || part.kind.as_deref().is_some_and(|kind| kind != "function")
            {
                return Err("Invalid provider tool call index or type");
            }
            let call = self.calls.entry(part.index).or_default();
            set_identity(&mut call.id, part.id)?;
            if let Some(function) = part.function {
                set_identity(&mut call.name, function.name)?;
                if let Some(arguments) = function.arguments {
                    call.arguments.push_str(&arguments);
                }
            }
        }
        let content = content.filter(|text| !text.is_empty());
        if let Some(text) = &content {
            self.text.push_str(text);
        }
        Ok(content)
    }

    fn finish(self) -> Result<Reply, &'static str> {
        let has_calls = !self.calls.is_empty();
        if has_calls != (self.finish == Some(Finish::ToolCalls)) {
            return Err("Provider tool calls lack a matching completion reason");
        }
        if self.finish.is_none() && self.text.is_empty() {
            return Err("Provider stream had no completed response");
        }
        let mut ids = HashSet::new();
        for (expected, (&index, call)) in self.calls.iter().enumerate() {
            if index != expected
                || call.id.trim().is_empty()
                || call.name.trim().is_empty()
                || !ids.insert(call.id.as_str())
                || serde_json::from_str::<serde_json::Map<String, Value>>(&call.arguments).is_err()
            {
                return Err("Incomplete or invalid provider tool call");
            }
        }
        Ok(Reply {
            text: self.text,
            calls: self.calls.into_values().collect(),
        })
    }
}

// OpenAI streams arguments, not identity. Some compatible servers repeat it.
fn set_identity(field: &mut String, incoming: Option<String>) -> Result<(), &'static str> {
    if let Some(value) = incoming.filter(|value| !value.is_empty()) {
        if field.is_empty() {
            *field = value;
        } else if *field != value {
            return Err("Provider changed tool call identity");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
