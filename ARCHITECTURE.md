# Architecture — Zerostack

Minimal coding agent in Rust, optimized for memory footprint and performance.
Single crate, no workspace. The Emacs client lives in `emacs/`; Rust lives in `src/`.

## Directory Layout

| Path | Responsibility |
|---|---|
| `src/main.rs` | Entry point, CLI dispatch, mode routing |
| `src/cli.rs` | `clap::Parser` CLI argument definition |
| `src/provider.rs` | LLM provider abstraction (type-erased: `AnyClient`, `AnyModel`, `AnyAgent` enums) |
| `src/auth.rs` | API key resolution (`AuthResolver`, `ProviderKind` enum) |
| `src/event.rs` | `AgentEvent` (streaming LLM output) enums |
| `src/agent/` | Agent lifecycle: `builder.rs` (rig Agent construction + tool injection), `runner.rs` (spawn, stream), `prompt.rs` (system prompts), `tools/` (core tool implementations, including feature-gated Veles search) |
| `src/session/` | Session state: `mod.rs` (messages, compactions, costs), `storage.rs` (JSON file I/O), `chat_history.rs` |
| `src/permission/` | Security: `checker.rs` (glob+regex rules), `ask.rs` (user prompt UI), `pattern.rs` |
| `emacs/zerostack.el` | The single interactive client: chat, history, dashboard, commands, and optional graphical widgets |
| `src/extras/program.rs` | Resolves the zerostack executable: the running image for this process to spawn or read, the installed path for a path another process resolves later |
| `src/extras/emacs.rs` | Native session daemon, streaming, questions, compaction, and transcript rendering |
| `src/extras/session_cli.rs` | Terminal bootstrap, daemon lifecycle and headless session launch |
| `src/extras/tracks/` | Personal agent routing, JSON responsibilities, scheduling and interactive tools |
| `src/extras/tracks/handoff.rs` | Durable coding-session outbox, owner import, receipts and optional SSH collection |
| `src/extras/emacs/imp/tracks.rs` | Session-scoped proposals, personal schedule and normal chat turn dispatch |
| `src/context/` | Skills and project instruction loading |
| `src/config/` | Configuration: `load.rs` merges built-in, system, personal and filtered project layers and writes sparse personal patches; `inspect.rs` explains sources and redacts secrets; `types.rs` defines nested settings |
| `src/logging.rs` | Tracing setup, optional log file, and the panic hook that writes crash reports under the data directory |
| `src/extras/` | Feature-gated extensions: `loop/` (headless), `mcp/` (MCP client), `subagents/` (separate-process task delegation + CoW workspaces), `git_worktree/` |
| `src/extras/memory/` | Shared Hindsight coding-agent memory: shared config, per-repository bank resolution, HTTP client, prompt injection and session write-back |
| `src/sandbox.rs` | `bwrap`/`zerobox` command wrapping |
| `src/fs.rs` | Filesystem utilities |
| `src/pricing.rs` | Token pricing constants |

## Key Types & Relationships

- **`Config`** (`src/config/mod.rs:22`) — central deserialized config, drives all runtime behavior.
- **`Cli`** (`src/cli.rs:9`) — `clap::Parser` args, overrides `Config` fields.
- **`AnyClient` / `AnyModel` / `AnyAgent`** (`src/provider.rs`) — provider-routing enums wrapping concrete clients, Rig `DynModel<Completion>` handles, and non-generic `Agent` values. `AnyAgent` provides `run_print()` and `spawn_runner()`.
- **`AgentRunner`** (`src/agent/runner.rs:12`) — holds `mpsc::Receiver<AgentEvent>`, spawned via `spawn_agent()`.
- **`AgentEvent`** (`src/event.rs:4`) — `Token`, `Reasoning`, `ToolCall`, `ToolResult`, `SubagentToolCall`, `Error`, `Done`.
- **`Session`** (`src/session/mod.rs:39`) — serializable state: messages, compactions, costs, permission allowlist, model/provider info.
- **`PermissionChecker`** (`src/permission/checker.rs:29`) — dual-layer (glob + regex) rules and `SecurityMode` dispatch.
- **`ContextFiles`** (`src/context/mod.rs:56`) — loaded repository instructions, skills, and architecture docs.

## Control flow

`main` routes headless commands and server modes before starting a terminal.
For interactive invocations, `terminal` replaces the process with `emacs -Q -nw`.
Emacs loads Lisp from the same executable (`--emacs-client`), then uses
`--emacs-launch` to attach to the selected daemon or start one. No checkout or
package installation is required. Arguments are data, never Lisp source.

Each daemon owns one session. Prompts go over a local socket. `run_prompt`
serializes ordinary turns and accepts queued follow-ups under the same lock.
The agent runner streams events to the daemon, which checks permissions,
persists the session and sends rendered lines to attached clients. Closing a
client leaves the main daemon and queue running. Worktree merges require an
explicit user action.

`btw` is a buffer-scoped channel on the existing Emacs connection, not a
session fork. The daemon passes an in-memory snapshot to an isolated worker
so shell state and live tool events cannot cross chats. The worker uses the
normal agent builder and renderer over an anonymous stream. It has no new
session identity, listener, registry entry or saved conversation. Each chat
owns its shell across agent rebuilds. Killing the buffer or losing the
connection stops the worker and its shell process group. The source removes
temporary tool and media files, not workspace edits. The worker is started
from the running image, so reinstalling zerostack under a running daemon does
not turn the launch into a missing file, and the worker is the build that
serialized its snapshot. The same rule covers the veles worker, subagents,
workspace jobs and the SSH handoff exchange; a path handed to systemd or
Emacs instead names the installed binary.
(`src/extras/emacs/imp/btw.rs`, `src/extras/program.rs`)

### Personal agent and Tracks

An ordinary interactive turn can propose a follow-up, not manage personal
tracks. The daemon checks permission, binds the proposal to its session and
saves it in `track-handoffs.json`. An attached Emacs client relays it using
the client's global owner setting. Independently, the personal daemon
can pull from explicitly trusted board hosts. Both paths use the same locked
import: the proposal UUID becomes the track UUID, the original draft digest
identifies retries independently of later edits, and only a committed track
gets a receipt. No store lock spans an SSH call.

One host owns `tracks.json` and one persistent personal session. That session
can create and manage tracks directly. The daemon owns the clock, posts deterministic reminders and admits the oldest
due investigation when idle. Scheduled prompts use the normal personal chat
driver, history, tools and permissions. The first reply settles the matching
run before queued follow-ups. Imported and legacy investigations require review;
interrupted claims pause instead of repeating potential side effects.

## Design Decisions

1. **One interactive client** — terminal and graphical Emacs share keyboard commands, session state and the wire protocol. Only graphical clients with WebKit advertise HTML support.
2. **Provider routing over erased Rig models** — enums preserve provider-specific routing and configuration; Rig 0.44 erases completion models and agent types. Contextual `Tool` and `DynamicTool` implementations retain zerostack permission checks. Streaming uses `Item<StreamEvent>` and `AgentHook` captures provider-native assistant turns for persisted reasoning replay. (`src/provider.rs`, `src/agent/runner.rs`, `src/session/mod.rs`)
3. **Permission: dual-layer (glob + regex) rules** — glob for fast path, regex for complex patterns. (`src/permission/checker.rs:29`)
4. **Session compaction** — when token count approaches context window, old messages are summarized and dropped, preserving a summary prefix. (`src/session/mod.rs:24`)
5. **Feature-gated extras** — The default build enables all features in `Cargo.toml`. Use `--no-default-features` and `--features` to select a subset.
6. **Tokio runtime** — The default `multithread` feature uses two worker threads. Without it, Tokio runs on the current thread.
7. **Process-isolated subagents** — `task` starts a zerostack child with its own persisted session and a read-only Emacs socket for real-time attachment. Write tasks use the current workspace by default. With `worktree: true`, they snapshot the current working state into a persistent CoW Git worktree or copied directory. A follow-up `task` can pass `session_id` to restart a finished child with its saved conversation and workspace. Reuse verifies parent ownership, unchanged access/model, and the current model allowlist; a per-session file lock rejects concurrent runs. Parent sessions store links and access rules for child transcripts/workspaces. (`src/extras/subagents/task_tool.rs`, `workspace.rs`, `src/extras/emacs.rs`)

8. **Worktree-shared Veles index** — the feature-gated embedded Veles tool stores indexes under the zerostack cache directory, keyed by the canonical Git common directory. Calls from all worktrees serialize through a per-repository file lock and refresh the shared index from the active worktree. (`src/agent/tools/veles.rs`)

9. **Shared persistent-session launcher** — `src/extras/session_cli.rs` owns systemd user-service creation, the process-group fallback, environment inheritance, private retained logs, session identity resolution, startup readiness, and timeout cleanup. Both `zerostack session start` and the Emacs client's `--emacs-launch` entry point call it. Emacs only connects to the returned socket; daemons run in a user service or in a separate process group if a user manager is unavailable. Those units belong to the account's user manager, which without lingering exits when the last login session closes; every host snapshot therefore reports `:linger`, and the board warns before a remote daemon can disappear that way. (`src/main.rs`, `src/extras/emacs_board.rs`, `emacs/zerostack.el`)

10. **Compact Emacs tool activity** — Rust owns call grouping, structured outcomes, and append-only structured detail logs. Live summaries are batched at 100 ms; Emacs updates a cached row by message index, with no transcript scan or per-call overlays. On demand, details show one cached row per call with status, duration, and output/diff links; full arguments and IDs open separately. Failures, permissions, and task/goal progress stay visible. Reconnects reconstruct compact history from canonical session messages. (`src/extras/emacs.rs`, `emacs/zerostack.el`)

11. **One core system prompt** — `src/agent/prompt.rs` defines task scope, quality, verification, safety, and communication. `build_preamble()` includes all context for one-shot modes. Emacs sessions use `build_static_preamble()` and versioned context messages; selectable prompt modes and prompt chaining are not supported. Security modes remain enforced by the permission checker.

12. **Hash-addressed file tools** — hashedit is the only edit system. Text reads stream a bounded continuous window while computing the file CRC; repeated reads remain recoverable. Edits accept compact references, explicit insertion/deletion operations, or CRC-guarded whole-file replacement. File tools coordinate through canonical-path advisory locks; creation uses atomic no-clobber publication. Edits preserve untouched bytes and return fresh references. External writers do not participate in these locks. (`src/agent/tools/read_text.rs`, `edit.rs`, `write.rs`, `src/fs.rs`)

13. **Model capabilities drive harness limits** — `src/model_discovery.rs` stores Codex model IDs and capabilities together in the account-scoped discovery cache (context window scaled by the effective-window percentage, input modalities, truncation policy, reasoning levels). The context window feeds compaction, the truncation policy becomes the process-wide ceiling for tool output (`src/extras/truncate.rs`, middle truncation), and the modality list decides whether image and audio attachments are valid. Models absent from discovery keep the baked table and the default policy, so offline and third-party providers are unaffected. Set `use-live-model-catalog = false` to pin the baked table.

14. **Media is costed as media** — `SessionAttachment` records its kind, model cost, and measured audio duration. `persist_bytes` costs an image by tiling, audio by duration (WAV headers parsed, other containers by size), and documents by bytes. The charge is added to the carrying message and to the session total, so compaction responds to real pressure instead of the text length of the user's prompt. `get_context_remaining` publishes the provider's last usage report to the model. (`src/session/mod.rs`, `src/extras/multimodal/mod.rs`, `src/agent/tools/context_remaining.rs`)
15. **Versioned context sections** — repository context (`AGENTS.md`, skills, `ARCHITECTURE.md`, working directory, attached files, `SUFFIX.md`) travels as fingerprinted section messages, not inside the system prompt. `src/agent/world_state.rs` diffs the current sections against the snapshot stored on the session (`Session::world_state`) and emits a full render, a replacement notice, a removal notice, or nothing. Compaction narrows the snapshot to the sections whose marker survived, so dropped context is re-emitted instead of silently assumed. The system prompt keeps only the static part (`build_static_preamble`), which keeps the cached prefix stable. One-shot modes (print, subagent children, loop) keep the full preamble and lose no repository context. Sessions serialize the snapshot; legacy sessions load with an empty one, which causes one full emission on first use. MCP servers describe their tools in the handshake (`InitializeResult::instructions`, or `server/discover` in the 2026-07-28 protocol); the daemon sends that text as the `mcp_instructions` section, labelled per server and ordered by server name, and connects MCP before assembling sections so the first turn already has them. (`src/agent/world_state.rs`, `src/agent/builder.rs`, `src/session/mod.rs`, `src/extras/mcp/mod.rs`, `src/extras/emacs.rs`)

16. **Persistent shell tool** — `bash` starts a process per call, so `cd`, `export`, `source`, background jobs, and REPL state die with the call. The `shell` tool keeps one `bash` alive for the session: commands are written to the child's stdin, output is framed by a per-shell nonce plus a per-call counter, and a trailing `printf ... $?` line tells the reader where the output ended and what the status was. The sandbox wraps the shell once (`wrap_command("exec bash 2>&1")`), so `bwrap` and `zerobox` still apply to the long-lived process, and permission checks stay per logical command through `split_bash_commands`. A timeout or a dead child drops the shell; the next call starts a clean one and reports why. Both command tools report live output: the dispatch hook puts the host call ID into a `bash` or `shell` call's arguments, the tool asks the client for a file, and each output line is appended to that file while the command runs, so a client tails one artifact for either tool. `bash` keeps its own path for per-call isolation and the `rtk` rewrite. (`src/agent/tools/shell.rs`, `src/agent/tools/bash.rs`, `src/agent/runner.rs`)

17. **Media from tools and models** — `model_caps` answers modality questions in three states, so "discovery does not describe this model" stays distinct from "this model refuses audio". `multimodal::filter_for_model` refuses unsupported media at attach time, on replayed user messages, and on tool results, because the active model can change between all three. Stored media is named after its CRC and length, so duplicate bytes cost one copy. Compaction cannot summarize audio, so `Session::compress` states which media it removed and that the recording is gone. (`src/agent/model_caps.rs`, `src/extras/multimodal/mod.rs`, `src/session/mod.rs`)
18. **Questions mid-turn** — `request_user_input` sends a question through the same ask channel the permission prompts use, so the turn pauses and the answer returns as a tool result instead of forcing the model to end its turn. Only `UserDecision::Answer` carries content; `Deny`, an empty answer, and a permission decision are distinct errors, because a model that mistakes a cancellation for an answer will act on nothing. `sleep` waits up to 300 s and reports when a request was capped. (`src/agent/tools/interact.rs`, `src/extras/emacs.rs`)

19. **Persistent effort and deadlines** — The session keeps the selected effort. Codex requests send `disabled` for `persistent`. The transport adds the provider's standing instructions and a separate turn budget. The root runner owns a task-local clock. Retries and compaction share it. Subagents do not start a root budget. The transport reconstructs the original deadline and at most one renewal on each full-history request. The Codex transport places the coding preamble and static budget policy in leading developer messages; changing deadlines follow all replayed messages so they do not invalidate the cached prefix. The session does not store these messages. For `ultra`, the transport selects the model's multi-agent effort with Codex fallbacks and adds delegation guidance only if the request includes `task`. (`src/agent/persistent.rs`, `src/provider.rs`, `src/agent/model_caps.rs`, `src/agent/runner.rs`)

## Dependencies

| Crate | Use |
|---|---|
| `rig 0.47` | Agent hooks, contextual tools, streaming, erased completion models, provider clients. `rig-core` is vendored at `vendor/rig-core` with a patch that lets the Responses API carry inline audio; see `docs/RIG_PATCH.md`. The crate is a facade over `rig-core`, `rig-agent`, `rig-http`, and `rig-reqwest`; custom transports implement `rig::http_client::HttpClientExt` |
| `clap 4` | Derive-based CLI argument parsing (`src/cli.rs:9`) |
| `tokio 1` | Async runtime, channels (`mpsc`), process, fs |
| `serde + serde_json + toml` | Config (TOML/JSON), session serialization (JSON) |
| `chrono`, `uuid` | Session timestamps and IDs |
| `pulldown-cmark 0.13` | Markdown → Emacs wire lines |
| `ignore 0.4` | `.gitignore`-aware file traversal (`find_files` tool) |
| `regex 1` | Permission pattern matching |
| `reqwest 0.13` | HTTP client (provider API calls via rig) |
| `tracing + tracing-subscriber` | Structured logging (`RUST_LOG` env var) |
| `mimalloc` | Global allocator (size + speed) |
| `compact_str`, `smallvec` | Heap-efficient small-string/small-vector types |
| `veles-core 0.6` | Optional embedded hybrid code search and persistent repository indexes |

Optional (`mcp` feature): `rmcp 3.13`, vendored at `vendor/rmcp` so user-configured MCP servers may use OAuth when their hostname resolves to a loopback address; see `docs/RMCP_PATCH.md` (MCP client with child-process + HTTP transport; tool results arrive as `ContentBlock` and calls answer as `CallToolResponse`).

## Entry Points

- **`main()`** (`src/main.rs:83`) — all modes dispatch from here
- **`--print`** / `-p` — `agent.run_print()` → single reply, then exit (`main.rs:243`)
- **`--loop`** — `run_headless_loop()` → iterative prompt/validate loop (`main.rs:262`)
- **Default** — launch terminal Emacs. `--continue` or `--session` selects an existing session.
- **`--emacs`** — native daemon. `--resume` alone lists saved sessions.

20. **Audio from a file read** — The agent builder selects the audio route. Codex and OpenAI Responses use the same model check for live reads and replay. The `read` tool returns text and an internal JSON audio part. The Responses encoder emits `input_audio` inside the function output. The runner sends the original bytes with the tool event. The session saves those bytes and charges the attachment to the tool result. Replay reconstructs the same audio part from storage. An omission notice describes only the current request. Persistent Emacs sessions check the account catalog before each prompt. The provider's combined audio window is tracked in the session: a recording it cannot carry is dropped oldest-first, the model keeps the path and a note saying the file can be read again, and an audio `read` reports what is left of the window so the model can size its next read. (`src/agent/tools/read.rs`, `src/agent/runner.rs`, `src/session/mod.rs`, `src/session/audio.rs`, `src/model_discovery.rs`)

21. **Vendored rig-core for audio on the Responses API** — upstream rig rejects `UserContent::Audio` on the Responses wire, and its history shaper then substitutes a text placeholder, so a recording vanished without an error. The tree vendors `rig-core` 0.47.2 under `vendor/` with an audio patch (`patches/rig-core-audio.patch`): the wire's `encodes()` claims inline base64 audio, and the encoder emits `input_audio` instead of failing. `[patch.crates-io]` selects it, so `rig`, `rig-agent`, `rig-http`, and `rig-reqwest` stay on crates.io. `provider_carries_audio` lists the routes that can carry audio after the patch; routes that cannot (`anthropic`, `ollama`) still refuse with a reason, and the multimodal tests distinguish "the model does not accept audio" from "the route cannot carry it". (`vendor/rig-core`, `patches/rig-core-audio.patch`, `docs/RIG_PATCH.md`, `src/provider.rs`, `src/extras/multimodal/mod.rs`)

22. **Session title events drive Emacs names and notifications** — `Session::title()` is the explicit `--name`/`/rename` name when set, otherwise the latest user message, so a title changes during a conversation. `update_meta_from_session` compares the title against the last published one and sends `(event :type session-title :title "...")` when it differs; it sends the form directly because `broadcast_event` calls back into it. The Emacs client stores the title, renames its buffer, and reads it when it notifies. Desktop notifications go through one seam, `zerostack-notify-function`, which defaults to `zerostack--send-notification` and runs `notify-send`; the ERT suite binds it to a recorder, so tests never notify the desktop. `permission-request` and `question-request` both mark `needs_attention.json` on the daemon side and notify on the client side; an answered last request or an attach dismisses the mark. A user-initiated compaction marks the session too, because it has no automatic continuation; a `render` request for the open session leaves that mark, only an `attach` clears it. Each machine keeps its attention store local; the Emacs board merges the local snapshot and every loaded remote snapshot into one global Needs attention queue and keeps each row's host, so opening or dismissing a row acts on the owning machine even when that machine is folded. The attention path takes a root directory so tests can point it at a temporary directory instead of the runtime directory. (`src/extras/emacs.rs`, `src/extras/emacs_attention.rs`, `emacs/zerostack.el`, `emacs/zerostack-test.el`)

23. **Image generation on the ChatGPT subscription** — `generate_image` is registered only on the Codex route (`ImageRoute::Codex`), which carries the subscription credential. It posts to the Codex Images endpoint (`{base}/images/generations`) with the same bearer token, account id, originator, and user agent that `CodexHttpClient` sends, so the request is billed to the plan's image quota instead of an API key. The model names the model slug (`gpt-image-2`); the backend may pick the final model and returns base64 image data. The tool validates the bytes, writes a new file under `generated_images/` unless the model names a path, and refuses to overwrite. When the model accepts image input, the picture rides the tool result as image content and the runner stores it as tool media, like a `read` image; otherwise the result carries only the path. The reply displays the saved file inline as a Markdown image, and the output `path` is checked under the `generate_image` permission key. (`src/agent/tools/image_gen.rs`, `src/agent/builder.rs`, `src/provider.rs`, `src/permission/mod.rs`)


24. **Oversized request bodies drop the oldest inline media** — Base64 attachments are re-sent with every request, so a provider's request-body byte cap can be reached long before its token context window fills. An OpenAI-compatible gateway reports that as a generic 400 (`read body failed: please check the request body`) rather than a context-length error. The rejection is non-retryable and also counts as context overflow, but before compaction runs `Session::retry_request_body` marks the oldest active inline attachment `request_evicted`, subtracts its token charge, saves the session, and retries with a textual note naming the file so the model can read it again. Only the newest attachment — the upload or tool result the model just asked for — stays even when it alone is too large. Replay honours the flag for user uploads and tool results, and the audio window ignores evicted recordings. When no older inline attachment remains, the same error enters context-limit compaction. (`src/session/request_body.rs`, `src/agent/runner.rs`, `src/extras/emacs.rs`)

25. **Loopback OAuth for user-configured MCP servers** — rmcp's OAuth address policy permits private answers only when it was built to allow them, and permits loopback answers only when the base URL itself names `localhost` or a loopback literal. A self-hosted server whose name resolves to `127.0.0.1` in the host's `/etc/hosts` (a container or reverse proxy on the same machine) was therefore rejected during login with `MCP authorization setup failed` and a `rejecting every resolved address` warning. The vendored rmcp copy adds `AuthorizationManager::new_allowing_private_and_loopback_addresses`, which keeps the private allowance and also allows loopback answers for the configured server; link-local, metadata and other reserved ranges stay blocked. (`vendor/rmcp`, `patches/rmcp-loopback.patch`, `docs/RMCP_PATCH.md`, `src/extras/mcp/oauth.rs`)

26. **The Responses wire validates the audio MIME** — the provider reads the MIME out of `audio_url` and rejects the whole request when it is not one of the formats it lists (`Invalid audio URL. Expected a raw base64 data URL with a supported audio MIME type.`), so a FLAC or AAC recording failed every turn that replayed it: the old gate asked only whether the model takes audio. `provider::RESPONSES_AUDIO_MIMES` names the accepted containers and `provider::validates_audio_mime` the routes whose data URL is checked; `media_refusal` takes the attachment's MIME alongside its kind, so `read` refuses an unsupported container with an ffmpeg hint, uploads get a warning, and replay replaces a stored recording of that format with a note. The audio window ignores recordings the wire refuses, since they never ride a request. (`src/provider.rs`, `src/extras/multimodal/mod.rs`, `src/agent/tools/read.rs`, `src/agent/runner.rs`, `src/session/audio.rs`)

27. **Persistent, Org-style board folds** — The Emacs board stores explicit fold states per host and node identity (`category`, `machine`, `project`, `worktree`, `workspace`, `subagents`) plus an optional depth in `board-folds.json` under the data directory; `zerostack-board-folds-file` overrides the path and `none` disables persistence. Top-level **Projects**, **Other workspaces**, and **Missing directories** categories are foldable like any other node. `TAB` cycles a node through folded, children and subtree, a numeric prefix 1–3 sets depth, `S-TAB` toggles top-level groups, and `RET` still opens. Renderers resolve explicit node state before inherited forced state, depth, legacy single-active auto-collapse, and open, so a row can be expanded individually under a folded or children parent and subtree expansion does not mutate every nested node. Collapsed and auto-collapsed nodes show a summary of hidden sessions (total, live, waiting and running); machine headers and category rows show the same summary. `M-x zerostack-board-reset-folds` clears saved state and session limits. (`emacs/zerostack.el`, `emacs/zerostack-test.el`)

28. **Hindsight memory is harness work, not a tool the model must recall to use** — MCP tools in zerostack are deferred behind `mcp_search_tools`, so a model told to call `recall` at the start of each task had to search first, then call a hashed name; few sessions did, and nothing wrote memory back. Persistent Emacs sessions instead speak the Hindsight HTTP API directly and read the shared coding-agent config (`~/.hindsight/coding-agent.json`, the one Claude Code, Codex and opencode use), with no zerostack memory settings and no project-local layer: a repository must not be able to steer memory. The bank is the git repository, worktree-aware (`coding-agent::{gitProject}`), so every agent on a repo shares it; a failed probe skips the session rather than guessing. The first prompt asks for one synthesized `reflect` (historian rules: past tense, no imperatives, verbatim rules) and injects it as the fingerprinted `<hindsight_memory>` section with calibrated framing, falling back to recall; compaction resets the session to a first prompt. A turn end appends the user prompt and final reply as a session document (`conversation:<session id>`) through the sessions API, falling back to one append-mode retain when the server has none; pending messages live on the session until delivered. `btw` chats, `task` subagents, read-only attaches and `--no-session` runs are skipped. A shared config that exists but does not run (invalid, disabled, gated, or a failed request) appends one muted transcript line saying why instead of skipping memory silently. The wait is visible and measured: a daemon-side `MemoryOp` guard publishes the operations in flight as a `memory-activity` event and in the `status` response, the Emacs prompt status line shows `hindsight reflect 3s` with the elapsed seconds ticking, and every request appends one record (op, outcome, milliseconds, timeout) to `hindsight-timings.jsonl`, which `zerostack memory timings` summarises. Each fetch and write-back is also a tool-style transcript row backed by a detail file: it names the query sent, the fallback when there was one, and the exact text the model was given or the messages written back. The rows are traces stored on the session (`MemoryState::traces`, not `Session::messages`), so they never enter model history, survive a rebuild, and are reindexed by compaction. (`src/extras/memory/`, `src/extras/memory/timing.rs`, `src/extras/emacs.rs`, `src/session/mod.rs`, `emacs/zerostack.el`, `docs/CONFIG.md`)

29. **Remote links let the handler choose** — In a remote Emacs session, a loopback web link (`localhost`, `127.x`, `[::1]`) names a service on the session host, not the Emacs machine. Clicking it opens an SSH local forward from an unused local port on the Emacs machine to that host port and browses the forwarded URL; other web links still open directly. Remote file links follow `browse-url` handler selection: when Emacs would handle the file internally (`browse-url-emacs`, such as source files and images), the link keeps opening through TRAMP `find-file`; when it would use an external browser (HTML, or user-configured `browse-url-handlers`), zerostack maps the file to TRAMP's `sshfs` method and passes the local FUSE path to `browse-url`, so relative assets and multiple files work without copying them. This needs `sshfs` and FUSE on the Emacs machine. One forward process per (host, remote port) is reused and cleaned up in `kill-emacs-hook`. (`emacs/zerostack.el`, `emacs/zerostack-test.el`)

30. **Codex cache diagnostics** — `ZEROSTACK_CACHE_TRACE=1` scopes a capture slot to each Rig stream poll. The transport fingerprints the final request components in memory; the matching completion supplies the actual usage. A client retains one prior snapshot; `codex-cache.jsonl` contains sizes, change categories and counts, never request content or hashes. (`src/provider/cache_trace.rs`, `docs/CONFIG.md`)

31. **Unknown tool calls go back to the model, not to the user** — Rig's run layer fails a turn with `UnknownToolCall` when the model calls a tool that is not advertised that turn, and its default is to end the run. MCP tools are exactly such tools: they are deferred behind `mcp_search_tools`, and compaction drops the discovery result that unlocked them, so the model has to search again. `InvalidToolFeedbackHook` in `src/agent/runner.rs` is attached to every built agent (`src/agent/builder.rs`) and answers `on_invalid_tool_call` with `InvalidToolCallAction::retry` plus `invalid_tool_feedback`: the unknown name, the allowed tools, and, when `mcp_search_tools` is allowed, that MCP tools return only after a fresh discovery. Every prompt site sets `max_invalid_tool_call_retries(2)`, so the model corrects itself and the rejected call never enters the session transcript. (`src/agent/runner.rs`, `src/agent/builder.rs`)
