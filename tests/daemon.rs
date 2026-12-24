//! Runs zadok against a real Codex app-server that uses a scripted model, so nothing is billed.
//!
//! Needs Codex, so it is ignored by default:
//!     cargo test -- --ignored
//! CODEX_BIN chooses the Codex binary (default: `codex`).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[test]
#[ignore = "needs a Codex binary"]
fn manages_sessions() {
    let daemon = Daemon::start();
    let dir = daemon.home.join("work");
    fs::create_dir(&dir).unwrap();
    let dir = dir.to_str().unwrap();

    // Starting and finishing.
    let id = daemon.new_session(dir, "hello");
    let (code, out) = daemon.zadok(&["wait", &id]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("[answer] Hello there."), "{out}");
    assert!(daemon.ok(&["ls"]).contains(&format!("{id} idle now")));
    assert_eq!(daemon.ok(&["ls", "--active"]), "no matching sessions\n");
    assert!(daemon.ok(&["ls", "HELLO"]).contains(&id));
    assert!(!daemon.ok(&["ls", "absent"]).contains(&id));
    assert!(
        daemon
            .ok(&["ls", "--cwd", dir, "--since", "1h"])
            .contains(&id)
    );
    assert!(!daemon.ok(&["ls", "--cwd", "/usr"]).contains(&id));
    assert!(daemon.ok(&["stop", &id]).contains("nothing to stop"));

    // The daemon does not trust the directory, so writing has to be asked for.
    let read_only = "its sandbox is read-only";
    assert!(
        !daemon
            .ok(&["new", dir, "--write", "hello"])
            .contains(read_only)
    );

    // Following progress in a turn that is still running.
    let baseline = last_item(&daemon.ok(&["show", &id]));
    assert_eq!(daemon.ok(&["send", &id, "progress"]), "started a turn\n");
    let (code, out) = daemon.zadok(&["wait", &id, "--progress", "--after", &baseline]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(" working "), "{out}");
    assert!(out.contains("[agent] Checking first."), "{out}");
    assert!(!out.contains("All checked."), "{out}");
    let (code, out) = daemon.zadok(&["wait", &id, "--progress", "--after", &last_item(&out)]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("[answer] All checked."), "{out}");
    assert!(!out.contains("Checking first."), "{out}");

    // Steering, queueing and timing out.
    daemon.ok(&["send", &id, "slow"]);
    assert!(daemon.ok(&["ls", "--working"]).contains(&id));
    assert_eq!(daemon.zadok(&["wait", &id, "-t", "0"]).0, 124);
    assert_eq!(
        daemon.ok(&["send", &id, "steer"]),
        "sent to the turn in progress\n"
    );
    assert!(
        daemon
            .ok(&["send", &id, "--queue", "hello"])
            .starts_with("queued")
    );
    daemon.wait_for(&id, "[answer] Steered.");
    daemon.wait_for(&id, "[answer] Hello there.");

    // Stopping.
    daemon.ok(&["wait", &id]);
    daemon.ok(&["send", &id, "slow"]);
    assert_eq!(daemon.ok(&["stop", &id]), "stopped\n");
    let (code, out) = daemon.zadok(&["wait", &id]);
    assert_eq!(code, 4, "{out}");
    assert!(out.contains(" interrupted "), "{out}");

    // Approvals, which outlive the connection that started the turn.
    for (reply, expected) in [("yes", true), ("no", false)] {
        let proof = Path::new(dir).join("proof");
        let _ = fs::remove_file(&proof);
        daemon.ok(&["send", &id, "approve"]);
        let (code, out) = daemon.zadok(&["wait", &id]);
        assert_eq!(code, 3, "{out}");
        assert!(out.contains("run: touch proof"), "{out}");
        assert!(out.contains("reason: To prove it."), "{out}");
        assert!(daemon.ok(&["ls", "--needs-input"]).contains(&id));
        assert!(daemon.ok(&["show", &id]).contains("run: touch proof"));
        let request = request_number(&out);
        assert_eq!(daemon.zadok(&["answer", &id, &request, "maybe"]).0, 1);
        assert_eq!(daemon.zadok(&["answer", &id, "9999", "yes"]).0, 1);
        assert!(!proof.exists());
        assert_eq!(daemon.ok(&["answer", &id, &request, reply]), "answered\n");
        assert_eq!(daemon.zadok(&["answer", &id, &request, "yes"]).0, 1);
        daemon.zadok(&["wait", &id]);
        assert_eq!(proof.exists(), expected);
    }

    // Questions.
    daemon.ok(&["send", &id, "ask"]);
    let (code, out) = daemon.zadok(&["wait", &id]);
    assert_eq!(code, 3, "{out}");
    assert!(
        out.contains("Which colour?\n    1. Red: Warm\n    2. Blue: Cool"),
        "{out}"
    );
    daemon.ok(&["answer", &id, &request_number(&out), "2"]);
    let (_, out) = daemon.zadok(&["wait", &id]);
    assert!(out.contains("Blue"), "{out}");

    // Failure.
    daemon.ok(&["send", &id, "fail"]);
    let (code, out) = daemon.zadok(&["wait", &id]);
    assert_eq!(code, 4, "{out}");
    assert!(out.contains("[error] "), "{out}");

    // Waiting for whichever session stops first.
    let slow = daemon.new_session(dir, "slow");
    let quick = daemon.new_session(dir, "hello");
    let (code, out) = daemon.zadok(&["wait", &slow, &quick]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(&format!("{slow} working")), "{out}");
    assert!(out.contains(&format!("{quick} idle")), "{out}");

    // Raw access.
    assert!(
        daemon
            .ok(&["rpc", "thread/loaded/list"])
            .starts_with("{\"data\":[")
    );
    let params = format!("{{\"threadId\":\"{quick}\"}}");
    daemon.ok(&["rpc", "thread/archive", &params]);
    assert!(!daemon.ok(&["ls"]).contains(&quick));
    let (code, out) = daemon.zadok(&["rpc", "no/such"]);
    assert_eq!((code, out.lines().count()), (1, 1), "{out}");
}

fn last_item(out: &str) -> String {
    let line = out
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("last: "));
    line.expect(out).to_owned()
}

fn request_number(out: &str) -> String {
    let (_, rest) = out.split_once("[request ").expect(out);
    rest.split_once(']').unwrap().0.to_owned()
}

struct Daemon {
    home: PathBuf,
    process: Child,
}

impl Daemon {
    fn start() -> Self {
        let home = std::env::temp_dir().join(format!("zadok-test-{}", std::process::id()));
        let control = home.join("app-server-control");
        fs::create_dir_all(&control).unwrap();
        for dir in [&home, &control] {
            fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        }
        let model = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = format!(
            r#"
model = "scripted"
model_provider = "scripted"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
[features]
default_mode_request_user_input = true
[model_providers.scripted]
name = "scripted"
base_url = "http://{}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
"#,
            model.local_addr().unwrap()
        );
        fs::write(home.join("config.toml"), config).unwrap();
        spawn(move || {
            for stream in model.incoming() {
                spawn(move || respond(stream.unwrap()));
            }
        });
        let socket = control.join("app-server-control.sock");
        let codex = std::env::var("CODEX_BIN").unwrap_or_else(|_| "codex".to_owned());
        let process = Command::new(codex)
            .args(["app-server", "--listen"])
            .arg(format!("unix://{}", socket.display()))
            .env("CODEX_HOME", &home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(home.join("stderr.log")).unwrap())
            .spawn()
            .expect("cannot run Codex; set CODEX_BIN");
        let daemon = Self { home, process };
        let deadline = Instant::now() + Duration::from_secs(20);
        while daemon.zadok(&["ls"]).0 != 0 {
            assert!(Instant::now() < deadline, "the app-server did not start");
            sleep(Duration::from_millis(100));
        }
        daemon
    }

    fn zadok(&self, args: &[&str]) -> (i32, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_zadok"))
            .args(args)
            .env("ZADOK_CODEX_HOME", &self.home)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let mut text = String::from_utf8(output.stdout).unwrap();
        text.push_str(&String::from_utf8(output.stderr).unwrap());
        let code = output.status.code().unwrap();
        println!("$ zadok {}\n{text}(exit code {code})\n", args.join(" "));
        (code, text)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out) = self.zadok(args);
        assert_eq!(code, 0, "{args:?}: {out}");
        out
    }

    fn new_session(&self, dir: &str, message: &str) -> String {
        let out = self.ok(&["new", dir, message]);
        out.split_once(' ').unwrap().0.to_owned()
    }

    fn wait_for(&self, id: &str, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.ok(&["show", id, "-n", "2"]).contains(text) {
            assert!(Instant::now() < deadline, "never saw {text}");
            sleep(Duration::from_millis(500));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// Plays the model: the latest user message picks the script.
fn respond(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let input = request["input"].as_array().cloned().unwrap_or_default();
    let latest = input.iter().rposition(|item| item["role"] == "user");
    let Some(latest) = latest else {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let script = input[latest]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    let output = input[latest..]
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].to_string());

    let mut events = vec![json!({ "type": "response.created", "response": { "id": "r" } })];
    match (script, output) {
        ("progress", None) => {
            events.push(message("commentary", "Checking first."));
            events.push(call(None, "exec_command", json!({ "cmd": "true" })));
        }
        ("progress", Some(_)) => {
            sleep(Duration::from_secs(6));
            events.push(message("final_answer", "All checked."));
        }
        ("approve", None) => events.push(call(
            None,
            "exec_command",
            json!({
                "cmd": "touch proof",
                "sandbox_permissions": "require_escalated",
                "justification": "To prove it.",
            }),
        )),
        ("ask", None) => events.push(call(
            Some("message_user"),
            "request_user_input",
            json!({ "questions": [{
                "id": "colour",
                "header": "Colour",
                "question": "Which colour?",
                "options": [
                    { "label": "Red", "description": "Warm" },
                    { "label": "Blue", "description": "Cool" },
                ],
            }] }),
        )),
        ("approve" | "ask", Some(output)) => events.push(message("final_answer", &output)),
        ("slow", _) => {
            sleep(Duration::from_secs(5));
            events.push(message("final_answer", "Slow."));
        }
        ("steer", _) => events.push(message("final_answer", "Steered.")),
        ("fail", _) => {
            let _ =
                stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 6\r\n\r\nbroken");
            return;
        }
        _ => events.push(message("final_answer", "Hello there.")),
    }
    events.push(
        json!({ "type": "response.completed", "response": { "id": "r", "usage": {
        "input_tokens": 0, "output_tokens": 0, "total_tokens": 0,
    } } }),
    );
    let mut reply =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            .to_owned();
    for event in events {
        let kind = event["type"].as_str().unwrap();
        reply.push_str(&format!("event: {kind}\ndata: {event}\n\n"));
    }
    let _ = stream.write_all(reply.as_bytes());
}

fn unique() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("item-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn message(phase: &str, text: &str) -> Value {
    json!({ "type": "response.output_item.done", "item": {
        "type": "message", "role": "assistant", "id": unique(), "phase": phase,
        "content": [{ "type": "output_text", "text": text }],
    } })
}

fn call(namespace: Option<&str>, name: &str, arguments: Value) -> Value {
    let mut item = json!({
        "type": "function_call", "id": unique(), "call_id": unique(),
        "name": name, "arguments": arguments.to_string(),
    });
    if let Some(namespace) = namespace {
        item["namespace"] = namespace.into();
    }
    json!({ "type": "response.output_item.done", "item": item })
}
