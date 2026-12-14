# Architecture — zerostack v1.4.0-rc2

Minimal coding agent in Rust, optimized for memory footprint and performance.
Single crate, no workspace. All source under `src/`.

## Directory Layout

| Path | Responsibility |
|---|---|
| `src/main.rs` | Entry point, CLI dispatch, mode routing |
| `src/cli.rs` | `clap::Parser` CLI argument definition |
| `src/provider.rs` | LLM provider abstraction (type-erased: `AnyClient`, `AnyModel`, `AnyAgent` enums) |
| `src/auth.rs` | API key resolution (`AuthResolver`, `ProviderKind` enum) |
| `src/event.rs` | `AgentEvent` (streaming LLM output) and `UserEvent` (TUI input) enums |
| `src/agent/` | Agent lifecycle: `builder.rs` (rig Agent construction + tool injection), `runner.rs` (spawn, stream), `prompt.rs` (system prompts), `tools/` (core tool implementations, including feature-gated Veles search) |
| `src/session/` | Session state: `mod.rs` (messages, compactions, costs), `storage.rs` (JSON file I/O), `chat_history.rs` |
| `src/permission/` | Security: `checker.rs` (glob+regex rules, doom-loop detection), `ask.rs` (user prompt UI), `pattern.rs` |
| `src/ui/` | Custom TUI on crossterm (no ratatui): `mod.rs` (event loop), `terminal.rs` (raw mode guard), `renderer.rs` (line buffer + viewport), `input/` (text editor + pickers), `status.rs`, `markdown.rs`, `event_handler.rs`, `cmd_picker.rs` |
| `src/context/` | Context gathering: embedded themes (`themes.rs`), skills, AGENTS.md/ARCHITECTURE.md loading |
| `src/config/` | Configuration: `load.rs` (TOML/JSON from disk+env, project-local `.zerostack/config.toml` override, unknown-key warnings), `types.rs` (QuickModel, CustomProvider, Colors, EditSystem) |
| `src/logging.rs` | Tracing setup, optional log file, and the panic hook that writes crash reports under the data directory |
| `src/extras/` | Feature-gated extensions: `loop/` (headless), `mcp/` (MCP client), `acp/` (ACP server), `memory/` (persistent memory), `subagents/` (separate-process task delegation + CoW workspaces), `git_worktree/`, `archmd/` |
| `src/sandbox.rs` | `bwrap`/`zerobox` command wrapping |
| `src/fs.rs` | Filesystem utilities |
| `src/pricing.rs` | Token pricing constants |

## Key Types & Relationships

- **`Config`** (`src/config/mod.rs:22`) — central deserialized config, drives all runtime behavior.
- **`Cli`** (`src/cli.rs:9`) — `clap::Parser` args, overrides `Config` fields.
- **`AnyClient` / `AnyModel` / `AnyAgent`** (`src/provider.rs`) — provider-routing enums wrapping concrete clients, Rig `DynModel<Completion>` handles, and non-generic `Agent` values. `AnyAgent` provides `run_print()` and `spawn_runner()`.
- **`AgentRunner`** (`src/agent/runner.rs:12`) — holds `mpsc::Receiver<AgentEvent>`, spawned via `spawn_agent()`.
- **`AgentEvent`** (`src/event.rs:4`) — `Token`, `Reasoning`, `ToolCall`, `ToolResult`, `SubagentToolCall`, `Error`, `Done`.
- **`UserEvent`** (`src/event.rs:27`) — `Key`, `ScrollUp/Down`, `Resize`, `Paste`, `MouseDown/Drag/Up`.
- **`Session`** (`src/session/mod.rs:39`) — serializable state: messages, compactions, costs, permission allowlist, model/provider info.
- **`PermissionChecker`** (`src/permission/checker.rs:29`) — dual-layer (glob + regex) rules, doom-loop detection, `SecurityMode` dispatch.
- **`TerminalGuard`** (`src/ui/terminal.rs:10`) — RAII for raw mode, alt screen, mouse capture.
- **`Renderer`** (`src/ui/renderer.rs:21`) — line-buffered viewport, markdown rendering, scroll/selection.
- **`InputEditor`** (`src/ui/input/mod.rs:22`) — text buffer, cursor, history, kill-ring, picker integration.
- **`ContextFiles`** (`src/context/mod.rs:56`) — loaded repository instructions, skills, themes, and architecture docs.

## Control Flow

```
CLI parse (main.rs:88) → config load → context load → session load
  │
  ├── --print-config → print and exit
  ├── --acp → extras::acp::serve()
  ├── --print → single agent.run_print() response
  ├── --loop → run_headless_loop() iterative mode
  └── (default) → ui::run_interactive()
```

### Interactive TUI Event Loop (`src/ui/mod.rs`)

Single `tokio::select!` with 4 branches (line ~310):
1. **`UserEvent` from `user_rx`** — keyboard/mouse/resize/paste from background event thread (polls crossterm every 50ms)
2. **`AgentEvent` from `agent_rx`** — streaming LLM tokens, tool calls, errors
3. **Permission `AskRequest` from `ask_rx`** — user must approve/reject tool calls
4. **Periodic refresh** (100ms) — spinner animation when agent is running

Key dispatch: `InputEditor::handle_key()` → `Some(text)` triggers `spawn_agent()` → stream events via `handle_agent_event()` which writes to `Renderer` and appends to `Session`.

## Data Flow

```
User input → InputEditor (buffer) → spawn_agent(prompt + history)
  │
  ▼
Agent (rig) → DynModel<Completion> (LLM API)
  │
  ▼ streaming
AgentEvent stream (Token, ToolCall, ToolResult, ...)
  │
  ├── handle_agent_event() → Renderer (viewport buffer) → crossterm draw commands
  ├── ToolCall → PermissionChecker.check() → {Allowed, Ask, Denied}
  │     ├── Ask → permission_handler (user approves/rejects via UI)
  │     └── Allowed → tool execution (bash/read/write/edit/grep/etc.)
  └── Done → Session.append() → session::storage::save_session()
```

Session is serialized to JSON files in `$XDG_DATA_HOME/zerostack/sessions/`. Chat history appended to `$XDG_DATA_HOME/zerostack/chat_history.jsonl`.

## Design Decisions

1. **Custom TUI over crossterm (no ratatui)** — keeps binary size minimal; project has its own line buffer, markdown renderer, scroll/selection. No widget tree overhead.
2. **Provider routing over erased Rig models** — enums preserve provider-specific routing and configuration; Rig 0.44 erases completion models and agent types. Contextual `Tool` and `DynamicTool` implementations retain zerostack permission checks. Streaming uses `Item<StreamEvent>` and `AgentHook` captures provider-native assistant turns for persisted reasoning replay. (`src/provider.rs`, `src/agent/runner.rs`, `src/session/mod.rs`)
3. **Permission: dual-layer (glob + regex) rules** — glob for fast path, regex for complex patterns. Doom-loop detection tracks repeated identical tool calls. (`src/permission/checker.rs:29`)
4. **Session compaction** — when token count approaches context window, old messages are summarized and dropped, preserving a summary prefix. (`src/session/mod.rs:24`)
5. **Feature-gated extras** — `loop`, `mcp`, `acp`, `memory`, `subagents`, `git-worktree`, `archmd`, and `veles` are compile-time features. Extras don't bloat builds that disable them.
6. **Single-threaded tokio by default** — `#[tokio::main(flavor = "current_thread")]` unless `multithread` feature enabled. Keeps resource usage low for a CLI tool.
7. **Process-isolated subagents** — `task` starts a zerostack child with its own persisted session and a read-only Emacs socket for real-time attachment. Write tasks use the current workspace by default. With `worktree: true`, they snapshot the current working state into a persistent CoW Git worktree or copied directory. A follow-up `task` can pass `session_id` to restart a finished child with its saved conversation and workspace. Reuse verifies parent ownership, unchanged access/model, and the current model allowlist; a per-session file lock rejects concurrent runs. Parent sessions store links and access rules for child transcripts/workspaces. (`src/extras/subagents/task_tool.rs`, `workspace.rs`, `src/extras/emacs.rs`)

8. **Worktree-shared Veles index** — the feature-gated embedded Veles tool stores indexes under the zerostack cache directory, keyed by the canonical Git common directory. Calls from all worktrees serialize through a per-repository file lock and refresh the shared index from the active worktree. (`src/agent/tools/veles.rs`)

9. **Shared persistent-session launcher** — `src/extras/session_cli.rs` owns systemd user-service creation, environment inheritance, private retained logs, session identity resolution, startup readiness, and timeout cleanup. Both `zerostack session start` and the Emacs client's `--emacs-launch` entry point call it. Emacs only connects to the returned socket; daemons run outside the caller's cgroup. (`src/main.rs`, `emacs/zerostack.el`)

10. **Compact Emacs tool activity** — Rust owns call grouping, structured outcomes, and append-only structured detail logs. Live summaries are batched at 100 ms; Emacs updates a cached row by message index, with no transcript scan or per-call overlays. On demand, details show one cached row per call with status, duration, and output/diff links; full arguments and IDs open separately. Failures, permissions, and task/goal progress stay visible. Reconnects reconstruct compact history from canonical session messages. (`src/extras/emacs.rs`, `emacs/zerostack.el`)

11. **One core system prompt** — `src/agent/prompt.rs` defines task scope, quality, verification, safety, and communication. `build_preamble()` adds tool guidance, repository context, skills, added files, memory, and `SUFFIX.md`; selectable prompt modes and prompt chaining are not supported. Security modes remain enforced by the permission checker.

12. **Hash-addressed file tools** — hashedit is the only edit system. Text reads stream a bounded continuous window while computing the file CRC; repeated reads remain recoverable. Edits accept compact references, explicit insertion/deletion operations, or CRC-guarded whole-file replacement. File tools coordinate through canonical-path advisory locks; creation uses atomic no-clobber publication. Edits preserve untouched bytes and return fresh references. External writers do not participate in these locks. (`src/agent/tools/read_text.rs`, `edit.rs`, `write.rs`, `src/fs.rs`)

13. **Model capabilities drive harness limits** — `src/model_discovery.rs` stores Codex model IDs and capabilities together in the account-scoped discovery cache (context window scaled by the effective-window percentage, input modalities, truncation policy, reasoning levels). The context window feeds compaction, the truncation policy becomes the process-wide ceiling for tool output (`src/extras/truncate.rs`, middle truncation), and the modality list decides whether image and audio attachments are valid. Models absent from discovery keep the baked table and the default policy, so offline and third-party providers are unaffected. Set `use-live-model-catalog = false` to pin the baked table.

14. **Media is costed as media** — `SessionAttachment` records its kind, model cost, and measured audio duration. `persist_bytes` costs an image by tiling, audio by duration (WAV headers parsed, other containers by size), and documents by bytes. The charge is added to the carrying message and to the session total, so compaction responds to real pressure instead of the text length of the user's prompt. `get_context_remaining` publishes the provider's last usage report to the model. (`src/session/mod.rs`, `src/extras/multimodal/mod.rs`, `src/agent/tools/context_remaining.rs`)
15. **Versioned context sections** — repository context (`AGENTS.md`, skills, `ARCHITECTURE.md`, memory, working directory, `/add`ed files, `SUFFIX.md`) travels as fingerprinted section messages, not inside the system prompt. `src/agent/world_state.rs` diffs the current sections against the snapshot stored on the session (`Session::world_state`) and emits a full render, a replacement notice, a removal notice, or nothing. Compaction narrows the snapshot to the sections whose marker survived, so dropped context is re-emitted instead of silently assumed. The system prompt keeps only the static part (`build_static_preamble`), which keeps the cached prefix stable. One-shot modes (print, subagent children, loop, ACP) keep the full preamble and lose no repository context. Sessions serialize the snapshot; legacy sessions load with an empty one, which causes one full emission on first use. (`src/agent/world_state.rs`, `src/agent/builder.rs`, `src/session/mod.rs`)

16. **Persistent shell tool** — `bash` starts a process per call, so `cd`, `export`, `source`, background jobs, and REPL state die with the call. The `shell` tool keeps one `bash` alive for the session: commands are written to the child's stdin, output is framed by a per-shell nonce plus a per-call counter, and a trailing `printf ... $?` line tells the reader where the output ended and what the status was. The sandbox wraps the shell once (`wrap_command("exec bash 2>&1")`), so `bwrap` and `zerobox` still apply to the long-lived process, and permission checks stay per logical command through `split_bash_commands`. A timeout or a dead child drops the shell; the next call starts a clean one and reports why. `bash` is untouched, so commands that need per-call isolation, live output streaming, or the `rtk` rewrite keep their path. (`src/agent/tools/shell.rs`)

17. **Media from tools and models** — `model_caps` answers modality questions in three states, so "discovery does not describe this model" stays distinct from "this model refuses audio". `multimodal::filter_for_model` refuses unsupported media at attach time, on replayed user messages, and on tool results, because the active model can change between all three. Stored media is named after its CRC and length, so duplicate bytes cost one copy. Compaction cannot summarize audio, so `Session::compress` states which media it removed and that the recording is gone. (`src/agent/model_caps.rs`, `src/extras/multimodal/mod.rs`, `src/session/mod.rs`)
18. **Questions mid-turn** — `request_user_input` sends a question through the same ask channel the permission prompts use, so the turn pauses and the answer returns as a tool result instead of forcing the model to end its turn. Only `UserDecision::Answer` carries content; `Deny`, an empty answer, and a permission decision are distinct errors, because a model that mistakes a cancellation for an answer will act on nothing. `sleep` waits up to 300 s and reports when a request was capped. (`src/agent/tools/interact.rs`, `src/ui/permission_handler.rs`)

19. **`persistent` is an effort, not a mode** — the effort is one value in a model's `supported_reasoning_levels`, so selecting `--reasoning-effort persistent` is the whole switch and a model that does not list it fails effort validation the same way `xhigh` does. `provider::supported_reasoning_efforts` uses discovered levels for Codex and provider-specific tables for other routes, so effort support has one source of truth. Codex request construction omits `reasoning.effort` for `persistent` and maps `ultra` to `max`. The session keeps the selected value. What the harness adds is a budget and one `<persistent_mode>` section: total, absolute deadline, refresh cadence, the resume instruction, and `sleep`. `Config::resolve_reasoning_effort` starts the budget, keeps it while the effort is unchanged so repeated resolution cannot restart the clock, and clears it when the effort moves away — which is why the effort can be changed mid-session and nothing has to be uninstalled. (`src/agent/persistent.rs`, `src/provider.rs`, `src/agent/model_caps.rs`, `src/config/mod.rs`)
## Dependencies

| Crate | Use |
|---|---|
| `rig 0.47` | Agent hooks, contextual tools, streaming, erased completion models, provider clients. `rig-core` is vendored at `vendor/rig-core` with a two-hunk patch that lets the Responses API carry inline audio; see `docs/RIG_PATCH.md`. The crate is a facade over `rig-core`, `rig-agent`, `rig-http`, and `rig-reqwest`; custom transports implement `rig::http_client::HttpClientExt` |
| `clap 4` | Derive-based CLI argument parsing (`src/cli.rs:9`) |
| `crossterm 0.29` | Terminal raw mode, color, cursor, mouse, paste events — TUI foundation |
| `tokio 1` | Async runtime (current_thread default), channels (`mpsc`), process, fs |
| `serde + serde_json + toml` | Config (TOML/JSON), session serialization (JSON) |
| `chrono`, `uuid` | Session timestamps and IDs |
| `pulldown-cmark 0.13` | Markdown → styled lines for TUI rendering |
| `ignore 0.4` | `.gitignore`-aware file traversal (`find_files` tool) |
| `regex 1` | Permission pattern matching |
| `reqwest 0.13` | HTTP client (provider API calls via rig) |
| `tracing + tracing-subscriber` | Structured logging (`RUST_LOG` env var) |
| `mimalloc` | Global allocator (size + speed) |
| `compact_str`, `smallvec` | Heap-efficient small-string/small-vector types |
| `veles-core 0.6` | Optional embedded hybrid code search and persistent repository indexes |

Optional (`mcp` feature): `rmcp 3.13` (MCP client with child-process + HTTP transport; tool results arrive as `ContentBlock` and calls answer as `CallToolResponse`). Optional (`acp` feature): `agent-client-protocol 0.12`.

## Entry Points

- **`main()`** (`src/main.rs:83`) — all modes dispatch from here
- **`--print`** / `-p` — `agent.run_print()` → single reply, then exit (`main.rs:243`)
- **`--loop`** — `run_headless_loop()` → iterative prompt/validate loop (`main.rs:262`)
- **`--acp`** — `extras::acp::serve()` → ACP server mode (`main.rs:210`)
- **Default (no flags)** — `ui::run_interactive()` → full TUI (`main.rs:295`)
- **`--resume`** / `--continue` / `--session <id>` — loads prior session before entering TUI/print

20. **Audio from a file read, on a patched route** — rig's tool-result content has no audio variant (only text, image, and JSON), so audio cannot ride a tool result the way an image does; audio reaches a model only as a user message. `read` therefore detects audio by signature or extension, refuses it above the media size cap, and registers the file in a pending list; `Session::add_tool_result_structured_with_context` takes the entries whose path appears in the result text, persists them under the session media directory, and attaches them to the tool-result record. `tool_result_messages` already converts such attachments into a user message and gates them on the model's modalities, so an audio-capable model receives the recording and any other model receives a one-line omission note. Entries are consumed once, and the attachment is charged to the message and the session. `Session::compress` reads media from both the message and the tool-result record, so a dropped recording is always stated in the summary. (`src/extras/multimodal/mod.rs`, `src/agent/tools/read.rs`, `src/session/mod.rs`)

21. **Vendored rig-core for audio on the Responses API** — upstream rig rejects `UserContent::Audio` on the Responses wire, and its history shaper then substitutes a text placeholder, so a recording vanished without an error. The tree vendors `rig-core` 0.47.2 under `vendor/` with two hunks (`patches/rig-core-audio.patch`): the wire's `encodes()` claims inline base64 audio, and the encoder emits `input_audio` instead of failing. `[patch.crates-io]` selects it, so `rig`, `rig-agent`, `rig-http`, and `rig-reqwest` stay on crates.io. `provider_carries_audio` lists the routes that can carry audio after the patch; routes that cannot (`anthropic`, `ollama`) still refuse with a reason, and the multimodal tests distinguish "the model does not accept audio" from "the route cannot carry it". (`vendor/rig-core`, `patches/rig-core-audio.patch`, `docs/RIG_PATCH.md`, `src/provider.rs`, `src/extras/multimodal/mod.rs`)
