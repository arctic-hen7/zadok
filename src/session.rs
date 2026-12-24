//! Finding sessions and reading their state from the daemon.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::{Client, Result};

/// Subagents are left out: they are managed by the session that started them.
const SOURCES: [&str; 4] = ["cli", "vscode", "exec", "appServer"];
const PAGE: usize = 100;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum State {
    NeedsInput,
    Working,
    Failed,
    Interrupted,
    Idle,
}

impl State {
    pub fn of(thread: &Value) -> Self {
        let status = &thread["status"];
        match status["type"].as_str() {
            Some("active") => match status["activeFlags"].as_array() {
                Some(flags) if !flags.is_empty() => Self::NeedsInput,
                _ => Self::Working,
            },
            Some("systemError") => Self::Failed,
            _ => Self::Idle,
        }
    }

    /// The state including how the latest turn ended, which the thread's status leaves out.
    pub fn with_turn(thread: &Value, turn: Option<&Value>) -> Self {
        let state = Self::of(thread);
        if state != Self::Idle {
            return state;
        }
        match turn.and_then(|turn| turn["status"].as_str()) {
            Some("failed") => Self::Failed,
            Some("interrupted" | "inProgress") => Self::Interrupted,
            _ => Self::Idle,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::NeedsInput | Self::Working)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => "needs-input",
            Self::Working => "working",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Idle => "idle",
        }
    }
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// The end of an ID is random. The start is a timestamp, so sessions started together share it.
pub fn short_id(id: &str) -> &str {
    id.len()
        .checked_sub(8)
        .and_then(|start| id.get(start..))
        .unwrap_or(id)
}

pub fn read(client: &mut Client, id: &str) -> Result<Value> {
    let mut response = client.call("thread/read", json!({ "threadId": id }))?;
    Ok(response["thread"].take())
}

/// Visits stored sessions, most recently updated first, until `visit` returns false.
pub fn each_stored(
    client: &mut Client,
    grep: Option<&str>,
    mut visit: impl FnMut(Value) -> bool,
) -> Result<()> {
    let mut cursor = Value::Null;
    loop {
        let mut params = json!({
            "cursor": cursor,
            "limit": PAGE,
            "sortKey": "updated_at",
            "sourceKinds": SOURCES,
        });
        let method = match grep {
            Some(term) => {
                params["searchTerm"] = term.into();
                "thread/search"
            }
            None => {
                params["modelProviders"] = json!([]);
                "thread/list"
            }
        };
        let mut page = client.call(method, params)?;
        for entry in page["data"].as_array_mut().into_iter().flatten() {
            let thread = if grep.is_some() {
                entry["thread"].take()
            } else {
                entry.take()
            };
            if !visit(thread) {
                return Ok(());
            }
        }
        cursor = page["nextCursor"].take();
        if cursor.is_null() {
            return Ok(());
        }
    }
}

/// Every working or waiting session. These are always loaded in the daemon.
pub fn active(client: &mut Client) -> Result<Vec<Value>> {
    let mut threads = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let mut page = client.call("thread/loaded/list", json!({ "cursor": cursor }))?;
        for id in page["data"].as_array().into_iter().flatten() {
            // A session can be unloaded between the two calls.
            let Ok(thread) = read(client, id.as_str().unwrap_or_default()) else {
                continue;
            };
            let is_subagent =
                thread["source"].get("subAgent").is_some() || !thread["parentThreadId"].is_null();
            if State::of(&thread).is_active() && !is_subagent {
                threads.push(thread);
            }
        }
        cursor = page["nextCursor"].take();
        if cursor.is_null() {
            return Ok(threads);
        }
    }
}

/// Resolves a full ID, or the end of one, to a full ID.
pub fn resolve(client: &mut Client, id: &str) -> Result<String> {
    let id = id.to_ascii_lowercase();
    if id.len() == 36 {
        return Ok(id);
    }
    if id.len() < 4
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return Err(format!("`{id}` is not a session ID; find it with `zadok ls`").into());
    }
    let mut found = Vec::new();
    for thread in active(client)? {
        if text(&thread, "id").ends_with(&id) {
            found.push(text(&thread, "id").to_owned());
        }
    }
    each_stored(client, None, |thread| {
        let full = text(&thread, "id");
        if full.ends_with(&id) && !found.iter().any(|other| other == full) {
            found.push(full.to_owned());
        }
        found.is_empty() || id.len() < 8
    })?;
    match found.len() {
        0 => Err(format!("no session `{id}`; find it with `zadok ls`").into()),
        1 => Ok(found.remove(0)),
        _ => Err(format!("`{id}` is ambiguous: {}", found.join(", ")).into()),
    }
}

/// The latest `count` turns with their items, oldest first.
pub fn turns(client: &mut Client, id: &str, count: usize) -> Result<Vec<Value>> {
    let mut turns = Vec::new();
    let mut cursor = Value::Null;
    while turns.len() < count {
        let mut page = turn_page(client, id, &cursor, (count - turns.len()).min(20))?;
        if let Some(data) = page["data"].as_array_mut() {
            turns.append(data);
        }
        cursor = page["nextCursor"].take();
        if cursor.is_null() {
            break;
        }
    }
    turns.reverse();
    Ok(turns)
}

/// The turns since an item, oldest first, without the items up to and including it.
pub fn turns_after(client: &mut Client, id: &str, item: &str) -> Result<Vec<Value>> {
    let mut turns = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let mut page = turn_page(client, id, &cursor, 2)?;
        for turn in page["data"].as_array_mut().into_iter().flatten() {
            let mut turn = turn.take();
            let items = turn["items"].as_array_mut();
            let position = items
                .as_ref()
                .and_then(|items| items.iter().position(|other| other["id"] == item));
            if let (Some(items), Some(position)) = (items, position) {
                items.drain(..=position);
                turns.push(turn);
                turns.reverse();
                return Ok(turns);
            }
            turns.push(turn);
        }
        cursor = page["nextCursor"].take();
        if cursor.is_null() {
            return Err(format!("no item `{item}` in session {}", short_id(id)).into());
        }
    }
}

fn turn_page(client: &mut Client, id: &str, cursor: &Value, limit: usize) -> Result<Value> {
    client.call(
        "thread/turns/list",
        json!({
            "threadId": id,
            "cursor": cursor,
            "limit": limit,
            "sortDirection": "desc",
            "itemsView": "full",
            "deferImages": true,
        }),
    )
}

/// Loads a session into the daemon if needed, and subscribes to it.
pub fn resume(client: &mut Client, id: &str) -> Result<()> {
    client.call(
        "thread/resume",
        json!({ "threadId": id, "excludeTurns": true }),
    )?;
    Ok(())
}

/// The requests a session is waiting on. The daemon sends them again to whoever resumes it.
pub fn pending(client: &mut Client, id: &str) -> Result<Vec<Value>> {
    resume(client, id)?;
    let mut requests: Vec<Value> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut timeout = Duration::from_secs(2);
    while Instant::now() < deadline
        && let Some(message) = client.receive(timeout)?
    {
        if message.get("id").is_some() && message["params"]["threadId"] == id {
            if !requests
                .iter()
                .any(|request| request["id"] == message["id"])
            {
                requests.push(message);
            }
            timeout = Duration::from_millis(300);
        } else if message["method"] == "serverRequest/resolved" {
            requests.retain(|request| request["id"] != message["params"]["requestId"]);
        }
    }
    Ok(requests)
}
