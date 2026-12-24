//! What each subcommand does. Each writes to `out` and returns the exit code.

use std::fmt::Write;
use std::io::{self, IsTerminal, Read};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::{Client, Result};
use crate::session::{self, State, short_id, text};
use crate::{AnswerArgs, ListArgs, NewArgs, SendArgs, ShowArgs, WaitArgs, render};

const NEEDS_INPUT: u8 = 3;
const FAILED: u8 = 4;
const TIMED_OUT: u8 = 124;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Thinking is reported less eagerly than messages, because there is so much of it.
const THINKING_INTERVAL: Duration = Duration::from_secs(20);

pub fn ls(args: ListArgs, out: &mut String) -> Result<u8> {
    let client = &mut Client::connect()?;
    let query = args.query.join(" ").to_lowercase();
    let cwd = args.cwd.as_deref().map(absolute).transpose()?;
    let matches = |thread: &Value| {
        let updated = thread["updatedAt"].as_i64().unwrap_or_default();
        render::title(thread).to_lowercase().contains(&query)
            && cwd
                .as_ref()
                .is_none_or(|cwd| Path::new(text(thread, "cwd")).starts_with(cwd))
            && args
                .since
                .is_none_or(|since| updated >= render::now() - since)
    };
    let only_active = args.active || args.working || args.needs_input;

    let active = session::active(client)?;
    // Only the daemon can search conversations, so active sessions are matched against its results.
    let mut found: Vec<Value> = match args.grep {
        Some(_) => Vec::new(),
        None => active
            .iter()
            .filter(|thread| matches(thread))
            .cloned()
            .collect(),
    };
    if !only_active || args.grep.is_some() {
        let oldest = args.since.map(|since| render::now() - since);
        session::each_stored(client, args.grep.as_deref(), |thread| {
            let updated = thread["updatedAt"].as_i64().unwrap_or_default();
            if oldest.is_some_and(|oldest| updated < oldest) {
                return args.grep.is_some();
            }
            let is_new = !found.iter().any(|other| other["id"] == thread["id"]);
            if is_new && matches(&thread) && (!only_active || State::of(&thread).is_active()) {
                found.push(thread);
            }
            only_active || found.len() <= args.limit
        })?;
    }
    found.retain(|thread| match State::of(thread) {
        State::NeedsInput => !args.working,
        State::Working => !args.needs_input,
        _ => !only_active,
    });
    found.sort_by_key(|thread| {
        let updated = thread["updatedAt"].as_i64().unwrap_or_default();
        (State::of(thread), -updated)
    });
    let more = found.len() > args.limit;
    for thread in found.iter().take(args.limit) {
        let _ = writeln!(out, "{}", render::session(thread, State::of(thread)));
    }
    if found.is_empty() {
        out.push_str("no matching sessions\n");
    } else if more {
        let _ = writeln!(out, "(more: raise -n, or narrow the search)");
    }
    Ok(0)
}

pub fn show(args: ShowArgs, out: &mut String) -> Result<u8> {
    let client = &mut Client::connect()?;
    let id = session::resolve(client, &args.id)?;
    let thread = session::read(client, &id)?;
    let turns = match &args.after {
        Some(item) => session::turns_after(client, &id, item)?,
        None => session::turns(client, &id, args.turns.max(1))?,
    };
    let state = State::with_turn(&thread, turns.last());
    let _ = writeln!(out, "{}", render::session(&thread, state));
    render::turns(out, &turns, args.full);
    if state == State::NeedsInput {
        requests(client, &id, out)?;
    }
    last(out, &turns, args.after.as_deref());
    Ok(0)
}

pub fn wait(args: WaitArgs, out: &mut String) -> Result<u8> {
    if args.progress && args.ids.len() > 1 {
        return Err("--progress follows one session at a time".into());
    }
    let client = &mut Client::connect()?;
    let mut ids = Vec::new();
    for id in &args.ids {
        ids.push(session::resolve(client, id)?);
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(args.timeout);
    if args.progress {
        return follow(client, &ids[0], args.after, started, deadline, out);
    }
    loop {
        let mut threads = Vec::new();
        for id in &ids {
            threads.push(session::read(client, id)?);
        }
        let stopped = threads
            .iter()
            .any(|thread| State::of(thread) != State::Working);
        if !stopped && Instant::now() < deadline {
            pause(deadline);
            continue;
        }
        let mut code = if stopped { 0 } else { TIMED_OUT };
        for (id, thread) in ids.iter().zip(&threads) {
            let turns = session::turns(client, id, 1)?;
            let state = State::with_turn(thread, turns.last());
            let _ = writeln!(out, "{}", render::session(thread, state));
            match state {
                State::Working => continue,
                State::NeedsInput => {
                    requests(client, id, out)?;
                    code = NEEDS_INPUT;
                }
                State::Failed | State::Interrupted if code == 0 => code = FAILED,
                _ => {}
            }
            if let (Some(turn), true) = (turns.last(), state != State::NeedsInput) {
                render::answer(out, turn);
            }
        }
        return Ok(code);
    }
}

/// Waits for a session to report something new, or to stop.
fn follow(
    client: &mut Client,
    id: &str,
    after: Option<String>,
    started: Instant,
    deadline: Instant,
    out: &mut String,
) -> Result<u8> {
    let after = match after {
        Some(item) => Some(item),
        None => render::last_item(&session::turns(client, id, 1)?).map(str::to_owned),
    };
    loop {
        // The state is read first, so that a turn's last items are never missed.
        let thread = session::read(client, id)?;
        let turns = match &after {
            Some(item) => session::turns_after(client, id, item)?,
            None => session::turns(client, id, 1)?,
        };
        let state = State::with_turn(&thread, turns.last());
        let has = |kind: &str| {
            turns.iter().any(|turn| {
                let items = turn["items"].as_array();
                items.is_some_and(|items| items.iter().any(|item| item["type"] == kind))
            })
        };
        let news =
            has("agentMessage") || has("reasoning") && started.elapsed() >= THINKING_INTERVAL;
        let timed_out = Instant::now() >= deadline;
        if state == State::Working && !news && !timed_out {
            pause(deadline);
            continue;
        }
        let _ = writeln!(out, "{}", render::session(&thread, state));
        render::turns(out, &turns, false);
        if state == State::NeedsInput {
            requests(client, id, out)?;
        }
        last(out, &turns, after.as_deref());
        return Ok(match state {
            State::NeedsInput => NEEDS_INPUT,
            State::Failed | State::Interrupted => FAILED,
            State::Working if !news => TIMED_OUT,
            _ => 0,
        });
    }
}

pub fn new(args: NewArgs, out: &mut String) -> Result<u8> {
    let message = message(&args.message)?;
    let dir = args.dir.canonicalize().map_err(|error| {
        format!(
            "cannot use {} as the directory: {error}",
            args.dir.display()
        )
    })?;
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()).into());
    }
    let client = &mut Client::connect()?;
    let mut params = json!({ "cwd": dir, "model": args.model });
    if args.write {
        params["sandbox"] = "workspace-write".into();
    }
    let started = client.call("thread/start", params)?;
    let id = text(&started["thread"], "id");
    if let Some(name) = args.name {
        client.call("thread/name/set", json!({ "threadId": id, "name": name }))?;
    }
    start_turn(client, id, &message)?;
    let _ = writeln!(
        out,
        "{} started in {} with {}",
        short_id(id),
        dir.display(),
        text(&started, "model"),
    );
    if started["sandbox"]["type"] == "readOnly" {
        let _ = writeln!(
            out,
            "note: its sandbox is read-only, so writes need approval; `new --write` avoids this"
        );
    }
    Ok(0)
}

pub fn send(args: SendArgs, out: &mut String) -> Result<u8> {
    let message = message(&args.message)?;
    let client = &mut Client::connect()?;
    let id = session::resolve(client, &args.id)?;
    let thread = session::read(client, &id)?;
    let state = State::of(&thread);
    if thread["status"]["type"] == "notLoaded" {
        session::resume(client, &id)?;
    }
    if args.queue && state.is_active() {
        let queued = json!({
            "threadId": id,
            "input": [{ "type": "text", "text": message }],
            "clientUserMessageId": format!("zadok-{}-{}", std::process::id(), render::now()),
        });
        client.call("thread/queue/add", queued)?;
        out.push_str("queued until the turn in progress ends\n");
        return Ok(0);
    }
    start_turn(client, &id, &message)?;
    out.push_str(match state {
        State::Working => "sent to the turn in progress\n",
        State::NeedsInput => {
            "sent, but the session will not see it until its pending request is answered\n"
        }
        _ => "started a turn\n",
    });
    Ok(0)
}

pub fn answer(args: AnswerArgs, out: &mut String) -> Result<u8> {
    let reply = message(&args.reply)?;
    let client = &mut Client::connect()?;
    let id = session::resolve(client, &args.id)?;
    let thread = session::read(client, &id)?;
    let requests = match State::of(&thread) {
        State::NeedsInput => session::pending(client, &id)?,
        _ => Vec::new(),
    };
    let request = requests
        .iter()
        .find(|request| render::request_id(&request["id"]) == args.request)
        .ok_or_else(|| {
            format!(
                "request {} is not pending; see `zadok show {}`",
                args.request,
                short_id(&id)
            )
        })?;
    let response = response(request, &reply)?;
    client.respond(&request["id"], response)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let Some(event) = client.receive(Duration::from_secs(1))? else {
            continue;
        };
        if event["method"] == "serverRequest/resolved"
            && event["params"]["requestId"] == request["id"]
        {
            out.push_str("answered\n");
            return Ok(0);
        }
    }
    Err("the daemon did not confirm the answer; check with `zadok show`".into())
}

/// Builds the reply to a request. Approvals only ever cover the one request.
fn response(request: &Value, reply: &str) -> Result<Value> {
    let reply = reply.trim();
    let params = &request["params"];
    let choice = match reply.to_lowercase().as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    };
    let approved = || choice.ok_or("answer this request with yes or no");
    Ok(match text(request, "method") {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "decision": if approved()? { "accept" } else { "decline" } })
        }
        "item/permissions/requestApproval" => {
            let mut granted = json!({});
            if approved()? {
                for key in ["network", "fileSystem"] {
                    if !params["permissions"][key].is_null() {
                        granted[key] = params["permissions"][key].clone();
                    }
                }
            }
            json!({ "permissions": granted, "scope": "turn" })
        }
        "item/tool/requestUserInput" => {
            let questions = params["questions"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let replies: Vec<&str> = match questions.len() {
                1 => vec![reply],
                _ => reply.lines().collect(),
            };
            if replies.len() != questions.len() {
                return Err(format!(
                    "there are {} questions; answer each on its own line",
                    questions.len()
                )
                .into());
            }
            let mut answers = json!({});
            for (question, reply) in questions.iter().zip(replies) {
                let option = reply
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|number| question["options"].get(number.checked_sub(1)?))
                    .map(|option| text(option, "label"));
                answers[text(question, "id")] =
                    json!({ "answers": [option.unwrap_or(reply.trim())] });
            }
            json!({ "answers": answers })
        }
        "mcpServer/elicitation/request" => match choice {
            Some(true) => json!({ "action": "accept", "content": {}, "_meta": null }),
            Some(false) => json!({ "action": "decline", "content": null, "_meta": null }),
            None => {
                let content: Value = serde_json::from_str(reply)
                    .map_err(|_| "answer this request with yes, no or a JSON object")?;
                json!({ "action": "accept", "content": content, "_meta": null })
            }
        },
        method => return Err(format!("{method} can only be answered in Codex").into()),
    })
}

pub fn stop(id: &str, out: &mut String) -> Result<u8> {
    let client = &mut Client::connect()?;
    let id = session::resolve(client, id)?;
    let thread = session::read(client, &id)?;
    let turns = session::turns(client, &id, 1)?;
    let turn = turns
        .last()
        .filter(|turn| State::of(&thread).is_active() && turn["status"] == "inProgress");
    let Some(turn) = turn else {
        out.push_str("nothing to stop: the session is not working\n");
        return Ok(0);
    };
    client.call(
        "turn/interrupt",
        json!({ "threadId": id, "turnId": turn["id"] }),
    )?;
    out.push_str("stopped\n");
    Ok(0)
}

pub fn rpc(method: &str, params: String, out: &mut String) -> Result<u8> {
    let params = if params == "-" { stdin()? } else { params };
    let mut params: Value =
        serde_json::from_str(&params).map_err(|error| format!("invalid JSON: {error}"))?;
    let client = &mut Client::connect()?;
    if let Some(id) = params.get_mut("threadId")
        && let Some(short) = id.as_str()
    {
        *id = session::resolve(client, short)?.into();
    }
    let result = client.call(method, params)?;
    let _ = writeln!(out, "{result}");
    Ok(0)
}

/// Starts a turn, or steers the one in progress, and returns once the daemon reports it.
/// Otherwise a `wait` straight afterwards could see the session as still idle.
fn start_turn(client: &mut Client, id: &str, message: &str) -> Result<()> {
    let started = client.call(
        "turn/start",
        json!({ "threadId": id, "input": [{ "type": "text", "text": message }] }),
    )?;
    let turn = &started["turn"]["id"];
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if State::of(&session::read(client, id)?).is_active() {
            break;
        }
        // A new session has no turns to list until its first one is stored.
        let turns = session::turns(client, id, 1).unwrap_or_default();
        if turns.last().is_some_and(|last| last["id"] == *turn) {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn requests(client: &mut Client, id: &str, out: &mut String) -> Result<()> {
    let requests = session::pending(client, id)?;
    for request in &requests {
        render::request(out, id, request);
    }
    if requests.is_empty() {
        out.push_str("(the request was just answered, or can only be answered in Codex)\n");
    }
    Ok(())
}

fn last(out: &mut String, turns: &[Value], after: Option<&str>) {
    if let Some(item) = render::last_item(turns).or(after) {
        let _ = writeln!(out, "last: {item}");
    }
}

fn pause(deadline: Instant) {
    sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
}

fn absolute(path: &Path) -> Result<std::path::PathBuf> {
    Ok(path.canonicalize().or_else(|_| std::path::absolute(path))?)
}

fn message(words: &[String]) -> Result<String> {
    let message = match words {
        [] => stdin()?,
        words => words.join(" "),
    };
    if message.trim().is_empty() {
        return Err("the message is empty".into());
    }
    Ok(message.trim_end().to_owned())
}

fn stdin() -> Result<String> {
    let mut stdin = io::stdin();
    if stdin.is_terminal() {
        return Err("give the text as an argument or on stdin".into());
    }
    let mut input = String::new();
    stdin.read_to_string(&mut input)?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, params: Value) -> Value {
        json!({ "id": 7, "method": method, "params": params })
    }

    #[test]
    fn approves_only_on_an_explicit_yes() {
        let command = request("item/commandExecution/requestApproval", json!({}));
        assert_eq!(
            response(&command, "yes\n").unwrap(),
            json!({ "decision": "accept" })
        );
        assert_eq!(
            response(&command, "No").unwrap(),
            json!({ "decision": "decline" })
        );
        assert!(response(&command, "yes please").is_err());
    }

    #[test]
    fn grants_requested_permissions_for_the_turn_only() {
        let network = json!({ "enabled": true });
        let permissions = request(
            "item/permissions/requestApproval",
            json!({ "permissions": { "network": network, "fileSystem": null } }),
        );
        assert_eq!(
            response(&permissions, "yes").unwrap(),
            json!({ "permissions": { "network": network }, "scope": "turn" })
        );
        assert_eq!(
            response(&permissions, "no").unwrap(),
            json!({ "permissions": {}, "scope": "turn" })
        );
    }

    #[test]
    fn answers_questions_by_option_number_or_text() {
        let options = json!([{ "label": "Red" }, { "label": "Blue" }]);
        let questions = request(
            "item/tool/requestUserInput",
            json!({ "questions": [{ "id": "a", "options": options }, { "id": "b" }] }),
        );
        assert_eq!(
            response(&questions, "2\n7").unwrap(),
            json!({ "answers": { "a": { "answers": ["Blue"] }, "b": { "answers": ["7"] } } })
        );
        assert!(response(&questions, "2").is_err());
    }
}
