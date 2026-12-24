//! A blocking JSON-RPC client for the Codex daemon's control socket.
//!
//! Messages stay as `serde_json::Value`: daemons update themselves, so only the fields that are
//! needed are read, and anything unknown is ignored.

use std::collections::VecDeque;
use std::env;
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_MESSAGE_BYTES: usize = 256 << 20;

/// High-volume notifications that are never used.
const IGNORED_NOTIFICATIONS: &[&str] = &[
    "item/agentMessage/delta",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/summaryPartAdded",
    "item/reasoning/textDelta",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "item/fileChange/patchUpdated",
    "thread/tokenUsage/updated",
];

pub struct Client {
    socket: WebSocket<UnixStream>,
    next_id: u64,
    inbox: VecDeque<Value>,
}

/// The Codex home whose daemon is used.
pub fn codex_home() -> Result<PathBuf> {
    for name in ["ZADOK_CODEX_HOME", "CODEX_HOME"] {
        if let Some(home) = env::var_os(name).filter(|home| !home.is_empty()) {
            return Ok(home.into());
        }
    }
    let home = env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join(".codex"))
}

impl Client {
    pub fn connect() -> Result<Self> {
        let path = codex_home()?.join("app-server-control/app-server-control.sock");
        let stream = UnixStream::connect(&path).map_err(|error| {
            format!(
                "cannot reach the Codex daemon at {}: {error}\n\
                 Check that it is running, and that ZADOK_CODEX_HOME points at its Codex home.",
                path.display()
            )
        })?;
        stream.set_read_timeout(Some(CALL_TIMEOUT))?;
        stream.set_write_timeout(Some(CALL_TIMEOUT))?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _) =
            tungstenite::client::client_with_config("ws://localhost/rpc", stream, Some(config))
                .map_err(|error| format!("the Codex daemon refused the connection: {error}"))?;
        let mut client = Self {
            socket,
            next_id: 0,
            inbox: VecDeque::new(),
        };
        client.call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "zadok",
                    "title": "Zadok",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "experimentalApi": true,
                    "requestAttestation": false,
                    "optOutNotificationMethods": IGNORED_NOTIFICATIONS,
                },
            }),
        )?;
        client.send(&json!({ "method": "initialized" }))?;
        Ok(client)
    }

    /// Calls a method and returns its result. Anything else that arrives is kept for `receive`.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "id": id, "method": method, "params": params }))?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let mut message = self
                .read(deadline)?
                .ok_or_else(|| format!("{method}: the Codex daemon did not reply in time"))?;
            if message.get("method").is_some() {
                self.inbox.push_back(message);
            } else if message["id"] == id {
                if let Some(error) = message.get("error") {
                    let text = error["message"].as_str().unwrap_or("unknown error");
                    // The daemon would list every method it has.
                    if text.contains(&format!("unknown variant `{method}`")) {
                        return Err(format!("the Codex daemon has no method {method}").into());
                    }
                    return Err(format!("{method}: {text}").into());
                }
                return Ok(message["result"].take());
            }
        }
    }

    /// Answers a request that the daemon sent.
    pub fn respond(&mut self, id: &Value, result: Value) -> Result<()> {
        self.send(&json!({ "id": id, "result": result }))
    }

    /// Returns the next notification or request from the daemon, or `None` after `timeout`.
    pub fn receive(&mut self, timeout: Duration) -> Result<Option<Value>> {
        if let Some(message) = self.inbox.pop_front() {
            return Ok(Some(message));
        }
        self.read(Instant::now() + timeout)
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        Ok(self.socket.send(Message::text(message.to_string()))?)
    }

    fn read(&mut self, deadline: Instant) -> Result<Option<Value>> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            self.socket.get_ref().set_read_timeout(Some(remaining))?;
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(Some(serde_json::from_str(&text)?)),
                Ok(Message::Close(_)) => {
                    return Err("the Codex daemon closed the connection".into());
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    return Ok(None);
                }
                Err(error) => {
                    return Err(format!("lost the connection to the Codex daemon: {error}").into());
                }
            }
        }
    }
}
