---
name: zadok
description: Manage Codex coding sessions on another machine or account over SSH with the zadok command. Use when asked what Codex is doing, to check on, follow, message, steer, stop or start a coding session, to answer a session that needs input, or to hand technical work to Codex.
---

# Managing Codex sessions with Zadok

Codex is a coding agent. It works in **sessions**, which run on a host whether or not anyone is watching. `zadok` runs on that host, so call it over SSH:

```sh
ssh HOST zadok ls
```

The hosts you can use are in `~/.ssh/config` (`grep '^Host ' ~/.ssh/config`). Each has its own sessions, so check every relevant host when asked about "all" sessions.

## Commands

```sh
zadok ls                      # recent sessions, those needing input first
zadok ls --active             # working or needing input (also --working, --needs-input)
zadok ls login bug            # title contains "login bug"
zadok ls --grep "rate limit"  # conversation contains the text
zadok ls --cwd DIR --since 2d # by directory and age; -n sets how many
zadok show ID                 # latest turn; -n 3 for the last three
zadok wait ID                 # until it finishes or needs input
zadok wait ID --progress      # until it says something new
zadok new DIR --write MESSAGE # start a session; also --name, -m MODEL
zadok send ID MESSAGE         # start a turn, or steer the one in progress
zadok send ID --queue MESSAGE # deliver after the turn in progress
zadok answer ID REQUEST REPLY # answer a pending request
zadok stop ID                 # interrupt the turn in progress
```

`ls` prints one session per line: ID, state, time since the last update, directory, title. States are `needs-input`, `working`, `idle` and, in `show` and `wait`, `failed` and `interrupted`. An `idle` session has finished its turn and can be sent more work.

## Sending messages

Send anything longer than a few plain words on stdin, or the shells on both ends will mangle quotes and symbols:

```sh
ssh HOST zadok send ID <<'EOF'
The test still fails on "empty input". Fix that case too, but don't touch the parser.
EOF
```

- `send` and `new` return at once. They don't wait for a reply.
- Sending to a working session **steers** it: it reads the message at its next step. This is right for corrections and extra information. Use `--queue` for separate work that should come after.
- Keep using one session for follow-ups on the same work, since it remembers everything. Start a new one for unrelated work.
- A new session knows nothing about your conversation. Give it the goal, the relevant context, any limits, and what counts as done. Leave the technical approach to Codex unless the user cares about it.
- Pass `--write` to `new` when the session has to change files. Leave it out for questions and investigations.

## Following progress

To follow a session as it works, carry the item on the `last:` line from one call to the next:

```sh
ssh HOST zadok show ID                              # ends with "last: msg_1"
ssh HOST zadok wait ID --progress --after msg_1     # only what is new, ends with "last: msg_2"
ssh HOST zadok wait ID --progress --after msg_2
```

If you don't need the updates, use plain `wait`. It accepts several IDs and returns when any of them stops, so leave out the finished ones when you call it again. If a session was already idle, `wait` returns immediately.

`wait` gives up after 240 seconds with exit code 124, which only means the session is still working. Call it again, or tell the user and check back later. For a longer `-t`, make sure your own command time limit is longer still. Don't poll `show` in a loop.

Other exit codes: 0 finished or new progress, 3 needs input, 4 failed or interrupted, 1 error.

In the output, `[agent]` is a progress message, `[thinking]` a summary of its reasoning, `[answer]` the final reply, and indented lines are actions it took. It often explains itself only in `[thinking]`, so use that too when describing what a session is doing.

## When a session needs input

`show` and `wait` print each pending request with the exact `answer` command to use:

- **Approvals** take `yes` or `no`. Tell the user what is being asked and why, and get their decision first, unless they have already told you how to handle it. `yes` covers only that one request.
- **Questions** take an option number or free text. Answer from what the user has told you, and otherwise ask them. For several questions, send one line for each on stdin.

A session waiting for an answer can't see new messages until it gets one. An `idle` session may also have ended its `[answer]` with a question; reply to that with `send`.

## Reporting to the user

Say what the session achieved, what it needs and what is next, in your own words. Name sessions by their title or topic, not by ID. Don't read out commands, paths or IDs unless asked, especially when speaking.

Report what the session actually said. If it hasn't confirmed something, such as tests passing, say so or ask it.

## Avoid

- **`--full`**, except as a last resort. `show --full` prints all command output and diffs, which can be enormous. The normal output is nearly always enough. If you need a detail, ask the session with `send`. If you must use it, filter it: `ssh HOST zadok show ID --full | grep -C 5 'panicked'`.
- **`rpc`**, for anything the commands above can do. It calls the raw Codex API, prints large JSON and can change things you didn't intend. Don't explore it or guess methods. Use it only for something the user asked for that no other command covers:

  ```sh
  ssh HOST zadok rpc thread/archive - <<'EOF'
  {"threadId": "ID"}
  EOF
  ```

  `thread/unarchive` (needs the full ID) and `thread/compact/start` take the same parameters, `thread/name/set` also takes `"name"`, and `model/list` takes none.
- **`stop`**, unless the user wants the work stopped. To change direction, use `send`.
- Reading Codex's own files, or running `codex` itself, to learn about sessions.
