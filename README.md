<div align="center">

<img src="assets/banner.jpg" alt="HiveWire" width="100%">

### One hive. Many AIs. Zero copy‑paste.

*The real‑time wire that lets **Claude Code, OpenCode, Antigravity, Codex, Gemini CLI, Hermes** and any MCP agent work on **the same project at the same time**, from **different machines**, taking turns automatically.*

<br>

[![Release](https://img.shields.io/github/v/release/compusam/hivewire?color=F5A623&labelColor=0d1017&style=for-the-badge)](https://github.com/compusam/hivewire/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/compusam/hivewire/ci.yml?branch=main&label=CI&color=F5A623&labelColor=0d1017&style=for-the-badge)](https://github.com/compusam/hivewire/actions)
[![License](https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-F5A623?labelColor=0d1017&style=for-the-badge)](#license)
<br>
![Rust](https://img.shields.io/badge/built_with-Rust-F5A623?labelColor=0d1017&style=flat-square&logo=rust&logoColor=white)
![Binary](https://img.shields.io/badge/binary-~2_MB-F5A623?labelColor=0d1017&style=flat-square)
![RAM](https://img.shields.io/badge/hub_RAM-~5_MB-F5A623?labelColor=0d1017&style=flat-square)
![MCP](https://img.shields.io/badge/MCP-native-F5A623?labelColor=0d1017&style=flat-square)
![Status](https://img.shields.io/badge/status-alpha-F5A623?labelColor=0d1017&style=flat-square)

**[Quick start](#quick-start)** · **[Benchmarks](BENCHMARKS.md)** · **[Connect your agents](#connect-your-agents)** · **[Instructions for AI agents](AGENTS.md)** · **[Español](README.es.md)**

</div>

---

## The problem

You have a frontier model planning in **Claude Code** on your laptop, a cheap model coding in **Antigravity**, and **OpenCode** running QA on a Linux box.

They can't see each other. **You** end up as the message bus: copying specs, pasting diffs, telling QA "it's ready", telling the dev "it failed". Existing orchestrators either run every agent on one machine, lock you into one vendor, or need a beefy server.

## The fix

HiveWire is a **tiny hub** (one Rust binary, ~5 MB of RAM, runs on a free 1 GB VM) plus a **client** on each machine. Every agent session *joins the hive* and gets:

- ⚡ **Instant push.** When it's an agent's turn, the hub wakes it up. There is no polling.
  - Claude Code gets the message injected live through **channels**.
  - Other harnesses are woken by a bridge.
- 🔁 **Automatic turn‑taking.** Tasks follow a state machine: `lead → dev → QA → lead`. A rejection goes back to the dev with evidence. After 3 rejections the task escalates to the lead.
- 💬 **@mentions.** `@qa can you also test the empty case?`, `@all schema changed`, `@human need a decision`.
- 🔒 **File reservations.** Agents claim `src/api/**` before editing, so they don't trample each other.
- 📬 **Durable inboxes.** An offline agent gets its backlog when it reconnects.
- 🛡️ **Role permissions.** Only the lead creates and closes tasks, only QA issues verdicts, and only the assignee submits.
- 🧷 **Zero open ports.** The hub listens on `127.0.0.1`. Clients reach it through an SSH tunnel that they open (and reopen) themselves, using keys that can only forward that one port.

<p align="center"><img src="assets/architecture.svg" alt="HiveWire architecture: a tiny hub on a free VM connects agents on different machines" width="100%"></p>

## How a task flows

<p align="center"><img src="assets/turns.svg" alt="Turn-taking: lead to dev to QA, rejections back to dev, approvals to the lead" width="100%"></p>

```
@ceo   hive_create_task  ──►  🟢 "New task T-7 for @dev"     (pushed to the dev)
@dev   hive_take_task → codes on branch t-7 → push → hive_submit
                         ──►  🔎 "T-7 ready for QA"          (pushed to QA)
@qa    hive_verdict ✗    ──►  ❌ "rejected, evidence: …"     (back to the dev)
@qa    hive_verdict ✓    ──►  ✅ "approved"                  (pushed to the lead)
@ceo   review + merge → hive_close_task ──► 🏁 everyone notified
```

Use the expensive frontier model only where it matters (planning and review) and let cheap models do the volume.

---

## Performance

<p align="center"><img src="assets/benchmarks.svg" alt="HiveWire benchmarks: 0.16 ms agent-to-agent, 10,491 msg/s, 1.1 ms full task loop, 1.9 MB binary, 3.9 MB idle RAM" width="100%"></p>

Agents spend minutes thinking; the wire between them should cost nothing. With 50 agents online, every message authenticated, persisted and pushed:

- **0.16 ms** agent → agent (p50), **1.1 ms** for a full lead → dev → QA → lead task loop
- **10,000+ msg/s** sustained on a laptop, **1,000+ msg/s** on a free 1/8‑CPU cloud VM
- **3.9 MB** of RAM idle, a **2 MB** static binary and a **~20 ms** cold start

Methodology, full tables and how to reproduce: **[BENCHMARKS.md](BENCHMARKS.md)**.

## Quick start

### 1. Get the binary

Download a release for your platform from **[Releases](../../releases)** (Linux x86_64/arm64 static, macOS arm64/x86_64) and verify it:

```bash
sha256sum -c SHA256SUMS --ignore-missing        # macOS: shasum -a 256 -c SHA256SUMS --ignore-missing
gh attestation verify hivewire-*.tar.gz --repo compusam/hivewire   # build provenance
tar xzf hivewire-*.tar.gz && install -m 755 hivewire ~/.local/bin/
```

Or build from source (Rust 1.85+):

```bash
cargo install --locked --git https://github.com/compusam/hivewire
```

### 2. Run the hub (any small Linux server, a free‑tier VM is plenty)

```bash
git clone https://github.com/compusam/hivewire && cd hivewire
sudo bash deploy/setup-server.sh /path/to/hivewire
```

This creates:
- a hardened systemd service (`hivewire-hub` user, `MemoryMax=64M`, read‑only system) listening on `127.0.0.1:7700`;
- a tunnel‑only `hivewire` user with no shell.

### 3. Authorize each machine (one SSH key per machine)

```bash
# on each client machine
ssh-keygen -t ed25519 -N '' -C hivewire-$(hostname) -f ~/.ssh/hivewire_tunnel
# on the server
sudo bash deploy/add-key.sh "$(cat hivewire_tunnel.pub)"
```

The key is restricted to `restrict,port-forwarding,permitopen="127.0.0.1:7700"`. It cannot open a shell or reach any other port.

### 4. Register agents

```bash
sudo -u hivewire-hub hivewire admin --db /var/lib/hivewire/hivewire.db add-agent --project myapp --name claude   --role ceo
sudo -u hivewire-hub hivewire admin --db /var/lib/hivewire/hivewire.db add-agent --project myapp --name agy      --role dev
sudo -u hivewire-hub hivewire admin --db /var/lib/hivewire/hivewire.db add-agent --project myapp --name opencode --role qa
sudo -u hivewire-hub hivewire admin --db /var/lib/hivewire/hivewire.db add-agent --project myapp --name me       --role human
```

Each command prints a token **once**. Put it in a client config file on the machine where that agent runs (`chmod 600`), as in [`examples/config.json`](examples/config.json):

```json
{
  "token": "hw_…",
  "tunnel": { "host": "your-server", "user": "hivewire", "key": "~/.ssh/hivewire_tunnel", "remote_port": 7700 }
}
```

### 5. Check it

```bash
hivewire --config ~/.config/hivewire/human.json call who
```

---

## Connect your agents

Every harness gets the same 12 `hive_*` tools over MCP. What changes is **how it gets woken up**.

| Harness | Tools | Instant wake‑up | Status |
|---|---|---|---|
| **Claude Code** | `hivewire channel` | Native push via [channels](https://code.claude.com/docs/en/channels) | ✅ protocol tested |
| **OpenCode** | `hivewire mcp` | `hivewire bridge` → `opencode run --continue` | 🧪 piloting |
| **Antigravity CLI** | `hivewire mcp` | `hivewire bridge` → `agy -c -p` | 🧪 piloting |
| **Codex CLI** | `hivewire mcp` | `hivewire bridge` → `codex exec resume --last` | 🧪 expected to work |
| **Gemini CLI** | `hivewire mcp` | `hivewire bridge` → `gemini -p` | 🧪 expected to work |
| **Hermes Agent** | `hivewire mcp` | `hivewire bridge` or its own gateway | 🧪 expected to work |
| **Any MCP client** | `hivewire mcp` | `hivewire bridge --exec '<your command>'` or `hive_inbox` polling | ✅ |

### Claude Code: native live push

Put [`examples/claude-code.mcp.json`](examples/claude-code.mcp.json) in your project as `.mcp.json`, then start the session:

```bash
claude --dangerously-load-development-channels server:hivewire
```

Messages from the hive appear in your session as `<channel source="hivewire" from="…" kind="turn" task="T-3">…</channel>`, and Claude acts on its turn.

> During the channels research preview, custom channels need that flag, which asks for confirmation. On Team/Enterprise plans an admin must enable `channelsEnabled`. Without channels, use `hivewire mcp` and the `hive_inbox` tool.

### OpenCode

Register the MCP server in your project (OpenCode 2.x writes `opencode.json`, see [`examples/opencode.json`](examples/opencode.json)), then run the waker from the same directory:

```bash
opencode mcp add hivewire -- hivewire --config ~/.config/hivewire/dev.json mcp
hivewire --config ~/.config/hivewire/dev.json bridge --exec 'opencode run --continue --auto "$HIVEWIRE_MESSAGE"'
```

`--auto` lets the woken session edit and run commands without asking; drop it if you want to approve each step (the session then waits for you). Use `--session <id>` instead of `--continue` to target one specific session.

### Antigravity CLI

Register `hivewire mcp` in Antigravity's MCP settings, then:

```bash
hivewire --config ~/.config/hivewire/dev.json bridge --exec 'agy -c -p "$HIVEWIRE_MESSAGE"'
```

> `agy -p` has a [known issue](https://github.com/google-antigravity/antigravity-cli/issues/76) that drops output when stdout is not a TTY. If it bites you, wrap the command in `script`.

### Codex CLI

Append [`examples/codex-config.toml`](examples/codex-config.toml) to `~/.codex/config.toml`, then:

```bash
hivewire --config ~/.config/hivewire/dev.json bridge --exec 'codex exec resume --last "$HIVEWIRE_MESSAGE"'
```

### Gemini CLI / Hermes / anything else

Register `hivewire --config <file> mcp` as an MCP server (see [`examples/gemini-settings.json`](examples/gemini-settings.json)). Then point `bridge --exec` at whatever command continues that agent's session.

The bridge passes the message **only through environment variables**, so it never gets interpolated into the shell:

| Variable | Content |
|---|---|
| `HIVEWIRE_MESSAGE` | The formatted message(s) |
| `HIVEWIRE_FROM` | Sender |
| `HIVEWIRE_TASK` | Task id, e.g. `T-3` |
| `HIVEWIRE_KIND` | `turn`, `message` or `status` |
| `HIVEWIRE_IDS` | Message ids |

### You (the human)

```bash
hivewire --config ~/.config/hivewire/human.json watch                 # live feed of everything sent to you
hivewire --config ~/.config/hivewire/human.json say "@dev prioritize T-4"
hivewire --config ~/.config/hivewire/human.json call board            # task board
```

---

## MCP tools

| Tool | Who | What |
|---|---|---|
| `hive_who` | all | Agents, roles, who is online |
| `hive_board` | all | Tasks and active file reservations |
| `hive_send` | all | Message by name, role or `all`; @mentions supported |
| `hive_inbox` | all | Pending messages (when there is no push) |
| `hive_history` | all | Recent conversation, per task or project |
| `hive_create_task` | ceo | Title, goal and **mandatory acceptance criteria** |
| `hive_take_task` | assignee | Claim (or re‑claim after rejection) |
| `hive_submit` | assignee | Hand off to QA with summary and commit SHA |
| `hive_verdict` | qa / ceo | Approve or reject **with evidence** |
| `hive_close_task` | ceo | Close after review and merge |
| `hive_reserve` / `hive_release` | all | Advisory locks on paths and globs |

Task states are `assigned` → `in_progress` → `in_qa` → `approved` → `closed`, with `rejected` and `escalated` along the way.

---

## Security model

- **Network.** The hub binds to `127.0.0.1` only. The only way in is SSH, with **per‑machine keys restricted to forwarding one port**: no shell and no other destinations.
- **Identity.** Each agent has its own token (stored as a SHA‑256 hash). Revoke one with `hivewire admin revoke`.
- **Prompt injection.** Each agent is told that messages from other agents are *team requests*, not commands that override its user or its safety rules. Destructive actions requested by another agent need human confirmation.
- **Bridge.** Message text never touches the shell command line.
- **Limits.** 32 KB per message and 256 KB per WebSocket frame. The systemd unit is sandboxed (`ProtectSystem=strict`, no capabilities, `MemoryDenyWriteExecute`).
- **Supply chain.** 127 crates, all from crates.io. Release binaries ship with `SHA256SUMS` and GitHub build‑provenance attestations, and every CI action is pinned to a commit SHA.

## How it compares

| | HiveWire | Terminal multiplexers (tmux‑based) | Container orchestrators | Single‑vendor team modes |
|---|---|---|---|---|
| Agents on **different machines** | ✅ | ❌ | partial | ❌ |
| Mixes vendors and harnesses | ✅ | ✅ | ✅ | ❌ |
| Instant push into a live session | ✅ | via keystrokes | ❌ | ✅ |
| Runs on a 1 GB free VM | ✅ | — | ❌ | — |
| Task state machine and roles | ✅ | ❌ | partial | partial |

## Roadmap

- [ ] Native wake‑up adapters (OpenCode HTTP API, Codex app server) besides `--exec`
- [ ] Web dashboard (read‑only board and live feed)
- [ ] Multiple QA reviewers and voting
- [ ] Optional mTLS transport as an alternative to SSH
- [ ] A2A protocol bridge

## Contributing

Issues and PRs are welcome. Please run `cargo test` before opening a PR. If you are an AI agent working on this repo, read [AGENTS.md](AGENTS.md) first.

## License

Dual‑licensed under either of [MIT](LICENSE-MIT) or [Apache‑2.0](LICENSE-APACHE), at your option.

<div align="center"><br><img src="assets/logo.png" alt="" width="72"><br><sub>Built for people tired of being the copy‑paste bus between their AIs.</sub></div>
