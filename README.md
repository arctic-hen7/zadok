# Zadok

Zadok is a small command line tool that lets AI agents manage [Codex](https://github.com/openai/codex) sessions. It does for agents what `codex agents` does for people: see what is running, follow progress, send messages, answer requests and start new work.

It is one binary that talks to the Codex daemon already running on the machine. It has no daemon, configuration file or state of its own, and it is meant to be used over SSH:

```console
$ ssh devbox zadok ls
9c41d07e needs-input 2m ~/code/api Upgrade the payment client
4be02f63 working now ~/code/site Fix the mobile menu
e817a5c9 idle 3h ~/code/api Find the cause of the slow login

$ ssh devbox zadok wait 4be02f63 --progress
4be02f63 working now ~/code/site Fix the mobile menu
[agent] The menu is hidden behind the banner. I'll raise it and check the other pages.
  edited ~/code/site/menu.css
last: msg_0c92
```

Sessions are shared with every other Codex client, so you can open one in the Codex TUI while an agent is managing it.

## Install

You need Rust, and Codex with its daemon running (`codex app-server daemon start`). Zadok was built against Codex 0.180 and tested on Linux. It should also work on macOS.

On the machine and account that run Codex:

```sh
cargo install --git https://github.com/arctic-hen7/zadok
```

Then check that it can reach the daemon:

```sh
zadok ls
```

## Set up SSH

1. Give the agent its own SSH key, and add the public key to `~/.ssh/authorized_keys` on the Codex account. A separate key is easy to revoke.

2. Make sure that `zadok` is found by commands run over SSH. These don't use a login shell, and many `~/.bashrc` files stop early for them. If `ssh devbox zadok ls` can't find it, add this at the **top** of `~/.bashrc`:

   ```sh
   export PATH="$HOME/.cargo/bin:$PATH"
   ```

3. If Codex doesn't use `~/.codex`, set its home in the same place:

   ```sh
   export ZADOK_CODEX_HOME="$HOME/.other/codex"
   ```

   Zadok uses `ZADOK_CODEX_HOME`, then `CODEX_HOME`, then `~/.codex`.

4. Install the [skill](skills/zadok/SKILL.md), which teaches the agent to use Zadok well.

> [!WARNING]
> An agent that can use Zadok can start sessions that run commands, so it effectively has full access to the account. Limiting its SSH key to Zadok wouldn't change that.

## Commands

| Command | What it does |
|---|---|
| `zadok ls [TITLE]` | Lists sessions, those needing input first |
| `zadok show ID` | Shows the latest turn: messages, activity and pending requests |
| `zadok wait ID...` | Waits until a session stops working or needs input |
| `zadok new DIR [MESSAGE]` | Starts a session |
| `zadok send ID [MESSAGE]` | Starts a turn, or steers the one in progress |
| `zadok answer ID REQUEST REPLY` | Answers an approval request or a question |
| `zadok stop ID` | Interrupts the turn in progress |
| `zadok rpc METHOD [JSON]` | Calls any [app-server](https://github.com/openai/codex/tree/main/codex-rs/app-server) method |

Run `zadok help COMMAND` for the options. These are the ones worth knowing:

- **Finding sessions:** `ls` takes `--active`, `--working`, `--needs-input`, `--cwd DIR` and `--since 2d`. `--grep TEXT` searches conversations instead of titles.
- **Following along:** `show` and `wait --progress` end with a `last:` line. Pass that item to `--after` next time to get only what is new.
- **Queueing:** `send --queue` delivers a message after the turn in progress, instead of steering it.
- **Permissions:** Codex gives sessions a read-only sandbox in directories it doesn't trust. `new --write` lets the session write to its directory.
- **Long messages:** leave the message out to read it from stdin, which also avoids quoting problems over SSH.

`wait` gives up after 240 seconds unless `-t` says otherwise. Its exit code says what happened:

| Code | Meaning |
|---|---|
| 0 | Finished, or reported progress |
| 1 | Zadok failed |
| 2 | Bad usage |
| 3 | Needs input |
| 4 | The turn failed or was interrupted |
| 124 | Timed out while still working |

## Good to know

- Turns keep running, and requests stay pending, when no client is connected.
- `answer ID REQUEST yes` approves that one request. Zadok never approves for a whole session or permanently.
- Commands that an administrator has set to need a human decision can't be approved through Zadok.
- Zadok won't start the daemon, because it may belong to a service manager.

## Development

```sh
cargo test                  # unit tests
cargo test -- --ignored     # end to end, against a real Codex with a scripted model
```

The end-to-end test uses a temporary Codex home and costs nothing to run. Set `CODEX_BIN` to choose the Codex binary.

## License

[Apache 2.0](LICENSE)
