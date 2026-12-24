//! Compact plain text for agents to read.

use std::env;
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::session::{State, short_id, text};

const TITLE_CHARS: usize = 80;
const COMMAND_CHARS: usize = 160;
const THINKING_CHARS: usize = 400;
const USER_CHARS: usize = 1_000;
const MESSAGE_CHARS: usize = 8_000;
/// Longer runs of activity between messages show only their end.
const ACTIONS_SHOWN: usize = 3;
const PATHS_SHOWN: usize = 3;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// Parses an age such as `30m` or `2d` into seconds.
pub fn parse_age(age: &str) -> Result<i64, String> {
    let invalid = || "use a number and a unit, such as 30m, 12h, 2d or 1w".to_owned();
    let unit = age.chars().last().ok_or_else(invalid)?;
    let seconds = match unit {
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        'w' => 7 * 24 * 60 * 60,
        _ => return Err(invalid()),
    };
    let count: u32 = age[..age.len() - 1].parse().map_err(|_| invalid())?;
    Ok(i64::from(count) * seconds)
}

fn age(seconds: i64) -> String {
    match seconds {
        ..60 => "now".to_owned(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// Collapses whitespace and shortens to one line.
pub fn one_line(value: &str, limit: usize) -> String {
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn shorten(value: &str, limit: usize, full: bool) -> String {
    let value = value.trim();
    match value.char_indices().nth(limit) {
        Some((end, _)) if !full => {
            let hidden = value[end..].chars().count();
            format!("{}… (+{hidden} characters)", &value[..end])
        }
        _ => value.to_owned(),
    }
}

pub fn title(thread: &Value) -> &str {
    match text(thread, "name") {
        "" => text(thread, "preview"),
        name => name,
    }
}

fn directory(path: &str) -> String {
    match env::var("HOME") {
        Ok(home) if path == home => "~".to_owned(),
        Ok(home) => match path.strip_prefix(&format!("{home}/")) {
            Some(rest) => format!("~/{rest}"),
            None => path.to_owned(),
        },
        Err(_) => path.to_owned(),
    }
}

/// The line that describes a session: ID, state, time since its last update, directory and title.
pub fn session(thread: &Value, state: State) -> String {
    let title = match one_line(title(thread), TITLE_CHARS) {
        title if title.is_empty() => "(untitled)".to_owned(),
        title => title,
    };
    format!(
        "{} {} {} {} {title}",
        short_id(text(thread, "id")),
        state.label(),
        age(now() - thread["updatedAt"].as_i64().unwrap_or_default()),
        directory(text(thread, "cwd")),
    )
}

/// Writes turns. Thinking is shown only for turns in progress: a finished turn has an answer.
pub fn turns(out: &mut String, turns: &[Value], full: bool) {
    for turn in turns {
        let working = turn["status"] == "inProgress";
        let mut actions = Vec::new();
        for item in turn["items"].as_array().into_iter().flatten() {
            match entry(item, full) {
                Entry::Message(message) => {
                    flush(out, &mut actions, full);
                    let _ = writeln!(out, "{message}");
                }
                Entry::Thinking(thought) => {
                    if working || full {
                        flush(out, &mut actions, full);
                        let _ = writeln!(out, "{thought}");
                    }
                }
                Entry::Action(action) => actions.push(action),
                Entry::Nothing => {}
            }
        }
        flush(out, &mut actions, full);
        if let Some(message) = turn["error"]["message"].as_str() {
            let _ = writeln!(out, "[error] {}", shorten(message, MESSAGE_CHARS, full));
        }
        if turn["status"] == "interrupted" {
            let _ = writeln!(out, "(interrupted)");
        }
    }
}

fn flush(out: &mut String, actions: &mut Vec<String>, full: bool) {
    let hidden = if full {
        0
    } else {
        actions.len().saturating_sub(ACTIONS_SHOWN)
    };
    if hidden > 0 {
        let _ = writeln!(out, "  (+{hidden} earlier actions)");
    }
    for action in actions.drain(..).skip(hidden) {
        let _ = writeln!(out, "  {action}");
    }
}

/// The answer that ended a turn, or its last message.
pub fn answer(out: &mut String, turn: &Value) {
    let last = turn["items"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|item| item["type"] == "agentMessage");
    if let Some(Entry::Message(message)) = last.map(|item| entry(item, false)) {
        let _ = writeln!(out, "{message}");
    }
    if let Some(message) = turn["error"]["message"].as_str() {
        let _ = writeln!(out, "[error] {}", shorten(message, MESSAGE_CHARS, false));
    }
}

/// The ID of the last item, for `--after`.
pub fn last_item(turns: &[Value]) -> Option<&str> {
    turns
        .iter()
        .rev()
        .find_map(|turn| turn["items"].as_array()?.last()?["id"].as_str())
}

enum Entry {
    Message(String),
    Thinking(String),
    Action(String),
    Nothing,
}

fn entry(item: &Value, full: bool) -> Entry {
    let action = |action: String| Entry::Action(action);
    match text(item, "type") {
        "userMessage" => Entry::Message(format!(
            "[user] {}",
            shorten(&user_input(&item["content"]), USER_CHARS, full)
        )),
        "agentMessage" => {
            let label = match text(item, "phase") {
                "final_answer" => "answer",
                _ => "agent",
            };
            let mut message = format!(
                "[{label}] {}",
                shorten(text(item, "text"), MESSAGE_CHARS, full)
            );
            for question in item["questions"].as_array().into_iter().flatten() {
                let _ = write!(message, "\n  asks: {}", text(question, "title"));
                if let Some(options) = question["options"].as_array() {
                    let options: Vec<_> = options.iter().filter_map(Value::as_str).collect();
                    let _ = write!(message, " ({})", options.join(" / "));
                }
            }
            Entry::Message(message)
        }
        "plan" => Entry::Message(format!(
            "[plan] {}",
            shorten(text(item, "text"), MESSAGE_CHARS, full)
        )),
        "reasoning" => {
            let summary: Vec<_> = item["summary"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            match summary.join("\n") {
                summary if summary.trim().is_empty() => Entry::Nothing,
                summary => {
                    let summary = if full {
                        summary
                    } else {
                        one_line(&summary, THINKING_CHARS)
                    };
                    Entry::Thinking(format!("[thinking] {summary}"))
                }
            }
        }
        "commandExecution" => {
            let command = command(text(item, "command"));
            let mut line = if full {
                format!("$ {command}")
            } else {
                format!("$ {}", one_line(&command, COMMAND_CHARS))
            };
            match item["exitCode"].as_i64() {
                Some(0) => {}
                Some(code) => {
                    let _ = write!(line, " (exit {code})");
                }
                None => {
                    let _ = write!(line, " ({})", text(item, "status"));
                }
            }
            let output = text(item, "aggregatedOutput");
            if full && !output.is_empty() {
                let _ = write!(line, "\n{}", output.trim_end());
            }
            action(line)
        }
        "fileChange" => {
            let changes = item["changes"].as_array().map_or(&[][..], Vec::as_slice);
            let paths: Vec<_> = changes
                .iter()
                .map(|change| directory(text(change, "path")))
                .collect();
            let mut line = match paths.len().checked_sub(PATHS_SHOWN) {
                Some(hidden) if hidden > 0 && !full => {
                    format!(
                        "edited {} (+{hidden} more)",
                        paths[..PATHS_SHOWN].join(", ")
                    )
                }
                _ => format!("edited {}", paths.join(", ")),
            };
            if item["status"] != "completed" {
                let _ = write!(line, " ({})", text(item, "status"));
            }
            if full {
                for change in changes {
                    let _ = write!(line, "\n{}", text(change, "diff").trim_end());
                }
            }
            action(line)
        }
        "mcpToolCall" => action(format!(
            "tool {}.{} ({})",
            text(item, "server"),
            text(item, "tool"),
            text(item, "status")
        )),
        "webSearch" => action(format!(
            "searched {}",
            one_line(text(item, "query"), COMMAND_CHARS)
        )),
        "collabAgentToolCall" => action(format!("subagent {}", text(item, "tool"))),
        "subAgentActivity" => action(format!("subagent {}", text(item, "agentPath"))),
        "hookPrompt" => Entry::Nothing,
        other => action(format!("({other})")),
    }
}

fn user_input(content: &Value) -> String {
    let parts: Vec<_> = content
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| match text(part, "type") {
            "text" => text(part, "text").to_owned(),
            other => format!("({other})"),
        })
        .collect();
    parts.join("\n")
}

/// Drops the `bash -lc` that Codex wraps commands in.
fn command(command: &str) -> String {
    match shlex::split(command) {
        Some(mut words) if words.len() == 3 && matches!(words[1].as_str(), "-lc" | "-c") => {
            words.remove(2)
        }
        _ => command.to_owned(),
    }
}

/// Writes a request that a session is waiting on, and how to answer it.
pub fn request(out: &mut String, id: &str, request: &Value) {
    let params = &request["params"];
    let number = request_id(&request["id"]);
    let mut choices = "yes|no";
    let what = match text(request, "method") {
        "item/commandExecution/requestApproval" => {
            let command = command(text(params, "command"));
            match params["networkApprovalContext"]["host"].as_str() {
                Some(host) if command.is_empty() => format!("allow network access to {host}?"),
                Some(host) => format!("allow network access to {host} for: {command}"),
                None => format!("run: {command}\n  in: {}", directory(text(params, "cwd"))),
            }
        }
        "item/fileChange/requestApproval" => match text(params, "grantRoot") {
            "" => "apply the file changes?".to_owned(),
            root => format!("allow writing below {}?", directory(root)),
        },
        "item/permissions/requestApproval" => format!("grant: {}", params["permissions"]),
        "item/tool/requestUserInput" => {
            choices = "ANSWER";
            let mut what = "question".to_owned();
            for question in params["questions"].as_array().into_iter().flatten() {
                let _ = write!(what, "\n  {}", text(question, "question"));
                let options = question["options"].as_array().into_iter().flatten();
                for (index, option) in options.enumerate() {
                    let _ = write!(
                        what,
                        "\n    {}. {}: {}",
                        index + 1,
                        text(option, "label"),
                        text(option, "description")
                    );
                }
            }
            what
        }
        "mcpServer/elicitation/request" => {
            choices = "yes|no|JSON";
            let mut what = format!(
                "{} asks: {}",
                text(params, "serverName"),
                text(params, "message")
            );
            for key in ["url", "requestedSchema"] {
                if !params[key].is_null() {
                    let _ = write!(what, "\n  {key}: {}", params[key]);
                }
            }
            what
        }
        method => {
            let _ = writeln!(out, "[request {number}] {method}: answer this one in Codex");
            return;
        }
    };
    let _ = writeln!(out, "[request {number}] {what}");
    if let Some(reason) = params["reason"].as_str() {
        let _ = writeln!(out, "  reason: {reason}");
    }
    let _ = writeln!(
        out,
        "  answer with: zadok answer {} {number} {choices}",
        short_id(id)
    );
}

pub fn request_id(id: &Value) -> String {
    match id.as_str() {
        Some(id) => id.to_owned(),
        None => id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_ages() {
        assert_eq!(parse_age("30m"), Ok(1_800));
        assert_eq!(parse_age("2d"), Ok(172_800));
        for invalid in ["", "d", "2", "-1d", "2y", "2é"] {
            assert!(parse_age(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn shortens_on_character_boundaries() {
        assert_eq!(one_line("a\n  b\tc", 80), "a b c");
        assert_eq!(one_line("ééé", 2), "éé…");
        assert_eq!(shorten("ééé", 2, false), "éé… (+1 characters)");
        assert_eq!(shorten("ééé", 2, true), "ééé");
    }

    #[test]
    fn unwraps_shell_commands() {
        assert_eq!(command("/bin/bash -lc 'ls -la | wc'"), "ls -la | wc");
        assert_eq!(command("git status"), "git status");
    }

    #[test]
    fn collapses_actions_and_hides_thinking_once_finished() {
        let mut items = vec![json!({"type": "reasoning", "summary": ["Looking"]})];
        for name in ["a", "b", "c", "d", "e"] {
            items.push(json!({"type": "commandExecution", "command": name, "exitCode": 0}));
        }
        items.push(json!({"type": "commandExecution", "command": "f", "exitCode": 2}));
        items.push(json!({"type": "agentMessage", "phase": "commentary", "text": "Found it."}));
        let turn = |status: &str| json!({"status": status, "items": items});
        let mut out = String::new();
        turns(&mut out, &[turn("completed")], false);
        let actions = "  (+3 earlier actions)\n  $ d\n  $ e\n  $ f (exit 2)\n[agent] Found it.\n";
        assert_eq!(out, actions);
        out.clear();
        turns(&mut out, &[turn("inProgress")], false);
        assert_eq!(out, format!("[thinking] Looking\n{actions}"));
    }
}
