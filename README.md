![banner](https://github.com/gi-dellav/zerostack/blob/main/assets/banner.png?raw=true)

---

# zerostack
Minimal coding agent written in Rust, inspired by [pi](https://pi.dev/docs/latest/usage) and [opencode](https://opencode.ai/).

*blogposts:* [what we built in 2 weeks](https://rocketup.pages.dev/posts/what_we_built_in_2_weeks/) [subagents design](https://rocketup.pages.dev/posts/how-zerostack-subagents-work/)

<a href="https://www.producthunt.com/products/zerostack-coding-agent/reviews/new?utm_source=badge-product_review&utm_medium=badge&utm_source=badge-zerostack&#0045;coding&#0045;agent" target="_blank"><img src="https://api.producthunt.com/widgets/embed-image/v1/product_review.svg?product_id=1236867&theme=light" alt="Zerostack&#0032;Coding&#0032;Agent - A&#0032;minimal&#0032;coding&#0032;agent&#0044;&#0032;with&#0032;a&#0032;bundle&#0032;of&#0032;innovative&#0032;features | Product Hunt" style="width: 250px; height: 54px;" width="250" height="54" /></a>

*note:* Want to support? Consider [donating here](https://ko-fi.com/gidellav); if you are a company interested in sponsoring zerostack, [contact me here](mailto:giuseppe.dellavedova8+sponsor@gmail.com). If you want to support without paying, check out [multistack](https://github.com/gi-dellav/multistack).

## Features

- **Multi-provider**: OpenRouter, OpenAI, Anthropic, Gemini, Ollama, plus custom providers
- **Standard tools**: all of the standard tools exposed to coding agents, as described by the opencode documentation.
- **Permission system**: configurable modes with per-tool patterns, session allowlists, and configurable mode-to-rule application policies
- **Session management**: save/load/resume sessions, auto-compaction to stay within context windows
- **Terminal and graphical Emacs**: one client for both displays. The terminal launcher includes the matching Lisp code.
- **Native Emacs client/protocol**: ERC-style Emacs client, project/worktree/session board, per-session Unix sockets, rendered markdown S-expression events, ephemeral artifacts, and Rust-rendered inline LaTeX SVGs
- **MCP support**: connect MCP servers for extended tooling (exposed as an optional compile-time feature)
- **Integrated Ralph Wiggum loops**: looping capabilities for long-horizon tasks
- **Git worktrees**: create isolated workspaces from the board or `--worktree NAME`.
- **Subagents**: Parallel and fast, used for exploring the codebase
- **ARCHITECTURE.md**: Our own companion file for AGENTS.md, it allows to offer a shared core knowledge for all agents working on the same codebase
- **Named sessions**: `--name` and `M-x zerostack-rename` label a session; listings and the Emacs board show the label, and `--session` accepts it
- **[Layered configuration](docs/CONFIG.md#configuration-layers)**: deploy shared defaults in `/etc/zerostack/config.toml`, keep personal and project overrides separate, and check their origins with `zerostack config sources`
- **Status signals**: run-state events (`start`, `stop`, permission waits) over a Unix socket ([docs/STATUS_SIGNALS.md](docs/STATUS_SIGNALS.md))
- **Hindsight memory**: persistent sessions share the Hindsight coding-agent memory bank with Claude Code, Codex and opencode, configured only in `~/.hindsight/coding-agent.json` ([docs/CONFIG.md](docs/CONFIG.md#hindsight-memory))

## Installation

For interactive sessions, install Emacs on `PATH` on a Unix system. A terminal-only
Emacs build works. The standalone client needs no init file or third-party packages.
Headless commands do not start Emacs.

### Homebrew (recommended)

```bash
brew tap gi-dellav/tap
brew trust gi-dellav/tap   # required for Homebrew 6.0.0+
brew install zerostack
# brew install multistack   # Run this to also install multistack (parallel agent manager)
```

### Script

```bash
curl -fsSL https://raw.githubusercontent.com/gi-dellav/zerostack/main/install.sh | bash
```

Or pick a tarball manually from [GitHub Releases](https://github.com/gi-dellav/zerostack/releases).

### Nix

Run directly with [`nix-run`](https://tangled.org/weethet.eurosky.social/nix-run/):

```console
$ nix-run https://github.com/gi-dellav/zerostack/archive/refs/heads/main.tar.gz
```

Add to profile:

```console
$ nix profile add --file https://github.com/gi-dellav/zerostack/archive/refs/heads/main.tar.gz
```

Add as an overlay to your system/project:

```nix
let
  pkgs = import nixpkgs {
    overlays = [
      # src thru input pinning mechanism, or use builtins.fetchTarball
      (import "${zerostack-src}/nix/overlay")
    ];
  };
in
pkgs.zerostack
```

The development shell pins Rust 1.99.0, including Cargo, rustfmt, Clippy,
rust-analyzer, and rust-src. Rig 0.44 requires Rust 1.95 or newer.
Run development commands through the Nix shell:

```bash
nix develop --file shell.nix --command cargo fmt
nix develop --file shell.nix --command cargo test
nix develop --file shell.nix --command cargo install --path . --debug
```

On x86-64 and ARM64 Linux, the development shell sets `CARGO_BUILD_TARGET`
to the musl target for the host CPU. Cargo installs a static executable that
can run on another Linux machine with the same CPU architecture, without
Nix or the build machine's shared libraries. To verify the installation, run:

```bash
nix develop --file shell.nix --command bash scripts/test-static-install.sh
```

The shell keeps the native target on macOS. Outside the shell, Cargo uses
its usual target. An explicit `--target` overrides the shell default.

On Linux, a binary built or installed outside the development shell is
dynamically linked against the build machine's glibc and Nix store. The Emacs
board's `emacs-remote` command uploads that local binary to remote hosts, where
it fails to start because the ELF loader is missing, and the board marks the
host unreachable. Install from the development shell and run
`scripts/test-static-install.sh`; see
[SSH hosts for the Emacs board](docs/CONFIG.md#ssh-hosts-for-the-emacs-board).

### Cargo

The default build includes all Zerostack features. To select a subset, use
`--no-default-features` with `--features`.

```bash
cargo install zerostack

# Example subset with loops, MCP, subagents, and ARCHITECTURE.md support
cargo install zerostack --no-default-features --features loop,mcp,subagents,archmd
```

The `rtk` feature wraps all bash tool commands through `rtk bash -lc <command>`
at build time. There is no user-facing runtime toggle; build without the feature
to keep the historical bash execution path. When compiled with `rtk`, the bash
tool exposes a per-call `disable_rtk` boolean so the agent can request raw command
output for commands where RTK filtering would get in the way.


_note:_ If you have questions or you want to collaborate on the project, please join the [dedicated Matrix chatroom](https://app.element.io/#/room/#zerostack-general:matrix.org).

If you want to orchestrate multiple zerostack agents from the terminal, also install [multistack](https://github.com/gi-dellav/multistack).

### Optional: sandbox mode

Install [bubblewrap](https://github.com/containers/bubblewrap) for `--sandbox`,
which runs every bash command inside an isolated environment to protect your
system from accidental or malicious damage:

```bash
# Debian/Ubuntu
apt install bubblewrap

# Fedora
dnf install bubblewrap

# Arch
pacman -S bubblewrap
```

There is also support for zerobox as an alternative sandbox backend.

## Quick start

```bash
# Set your API key (OpenRouter is default)
export OPENROUTER_API_KEY="[api_key]"

# Terminal Emacs, using the current directory
zerostack

# Start with a prompt
zerostack "Explain this project"

# Monochrome terminal
zerostack --no-color

# One-shot mode
zerostack -p "Explain this project"

# Continue last session
zerostack -c

# Explicit provider/model
zerostack --provider openrouter --model deepseek/deepseek-v4-flash

# ChatGPT Codex subscription auth
zerostack auth login codex
zerostack --provider openai-codex --model gpt-5.1-codex

# Native Emacs socket session
zerostack --emacs
zerostack --emacs-list
zerostack --emacs-board

# Isolated native Emacs demo, no API key required
nix run .#demo
```

The demo flake app provides a graphical Emacs build with SVG image support plus
TeX/dvisvgm.

## Native Emacs Client

Running `zerostack` starts `emacs -Q -nw` with the client embedded in the binary.
Use `RET` to send, `M-RET` for a newline, `C-c /` for commands and `C-c z` for
the project board. From a remote session it opens the local board without
pinning the remote directory. `C-c C-c` aborts work. `C-x C-c` exits the standalone Emacs
and **detaches**: it does not stop the daemon or merge a worktree. Return with
`zerostack -c` or `zerostack --session NAME`. To stop a daemon, use `s` on the board.
Graphical clients with WebKit can also display interactive HTML.

To use your own Emacs instead, load the same client from the checkout:


```elisp
(add-to-list 'load-path "/path/to/zerostack/emacs")
(require 'zerostack)
```

Use `M-x zerostack` to start and connect to `zerostack --emacs`, or
`M-x zerostack-connect` to attach to an existing Unix socket. Normal input sends
prompts. The command menu on `C-c C-m` or `C-c /` uses standard completion without
Hydra. With Hydra installed, use `/` in the menu to see the full list.
Permission requests render as inline buttons below the input
prompt. Chat buffers are named from the session title and worktree directory, and
the client reuses the existing chat buffer when the same session is opened again
from the board, socket, or `--session` startup path. The chat transcript only contains server-rendered conversation lines; routine
client notices like ready/tool/done events are not inserted into the buffer.
Thinking and actionable status are kept on the single prompt line.

Use `C-c / -> attach` to queue files for the next prompt. File paths are sent to
the native worker for validation; text files become extra context and, when built
with the `multimodal` feature, recognized image/audio/PDF files become model
media attachments for the next turn. Clipboard attachment accepts actual PNG,
JPEG, GIF, or WebP image data only; clipboard text, including file paths and file
URIs, is pasted normally. Clipboard reads use Emacs GUI image selection targets
first and fall back to `wl-paste`, `xclip`, or `pngpaste` when available.
Submitted media is copied into session-owned storage, displayed on its user turn,
and restored into provider history when the session is resumed. With the same
feature enabled, the `read` tool locally decodes and validates PNG, JPEG, static
GIF, and static WebP files before sending them to image-capable models as
multimodal tool results. Animated images are rejected.
For screenshots and other image clipboard data, `zerostack-mode` also registers
an Emacs `yank-media` handler, so `M-x yank-media` and `C-c / -> attach ->
clipboard` use Emacs' native media clipboard path before the lower-level
fallbacks.

Use `M-x zerostack-board` for a project tree grouped by canonical Git repo,
worktree, and session. It is backed by `zerostack --emacs-board`, a lightweight
command that prints one Emacs-readable S-expression and exits. The board groups
its tree under foldable **Projects**, **Other workspaces**, and **Missing
directories** categories. Each worktree/workspace initially shows the first five
sessions, sorted with live sessions first and then by most-recent update; press
RET on the `show 5 more` row to expand more. Use `j` to jump to a visible board
item with completion, `o` to choose and open one, and `A` to dismiss and open a
session from Needs attention. The Needs attention queue is global: it collects
the local machine and every loaded SSH host in one list above the machines, and
remote rows name their host. `TAB` cycles a row through folded, children and
subtree; `C-u TAB` expands its subtree and `C-u -TAB` collapses it. `S-TAB`
folds or expands every top-level group, and `C-u 1/2/3 TAB` sets the view depth
to machines/projects, worktrees, or sessions. Fold state and depth persist in
`board-folds.json` under the zerostack data directory; use
`M-x zerostack-board-reset-folds` to clear them. Folded and auto-collapsed rows
summarize hidden sessions with total, live, waiting, and running counts. The
board keeps actions pragmatic: `c` creates a
worktree from a project or a new session from a worktree. New worktree branches
start at `origin/HEAD`, with a default path named `<repo>_<branch>`. Config
buttons update the persisted provider/model defaults, `s` stops a live session
process, and `x` moves a worktree/session to trash after confirmation.

Ask in chat, “Keep an eye on this PR and let me know if anyone requests changes.”
The assistant hands the follow-up to your personal agent as a track. On the
board, `a` opens the personal chat and `t` manages an existing track. The personal
daemon runs reminders and scheduled chat turns locally or on a trusted SSH host.
Review and resume investigations imported from coding sessions.
See [Personal agent and Tracks](docs/TRACKS.md) for setup and offline delivery.

The Nix dev shell includes Emacs with SVG image support plus TeX/dvisvgm.
LaTeX spans are rendered by zerostack into ephemeral SVG artifacts and displayed
strictly in-place in the chat buffer. The source `.tex` artifact remains
available only when explicitly opened via an artifact link, `C-c C-o`, or the
latest-artifact command menu action:

```bash
nix develop --file shell.nix --command emacs --batch -Q -L emacs -l zerostack -l zerostack-test -f ert-run-tests-batch-and-exit
```

The ERT suite covers the command menu, attachment UI, board rendering/actions, every
native protocol command/event the client currently sends or receives,
artifact/LaTeX handling, and a local Unix-socket end-to-end round trip against a
mock native server.

For a live no-API-key demo, run `nix run .#demo` from a checkout. The flake app
uses a Nix-built demo runner, graphical Emacs, TeX/dvisvgm, and a regular
`zerostack` binary built with the `multimodal` and `rtk` features enabled. The example
creates isolated data/runtime/config dirs, dummy Git projects and worktrees,
saved sessions, a local OpenAI-compatible mock provider, starts ordinary
`zerostack --emacs` workers, opens graphical Emacs on `zerostack-board`, connects
to a live session, and sends a delayed multi-tool prompt. The dummy projects seed
project-local skills under `.claude/skills` and `.opencode/skills`, so the workers
exercise the same skill discovery path as normal sessions. The board data also
includes a single huge saved transcript, a crowded worktree with more than ten
sessions to demonstrate `show 5 more`, and non-Git workspaces so the separate
category is visible. The mock provider
streams visible reasoning, cycles through the built-in tools it is offered
(`read`, `list_dir`, `find_files`, `grep`, `task` subagent, `write`, `edit`,
`bash`, and `write_todo_list`), runs one bash command through the demo RTK path
and a second bash command with `disable_rtk: true`, deliberately produces one
slow 30-second raw bash result so the live output artifact visibly tails in Emacs,
reads that saved path back through the normal `read` tool, then returns rendered Markdown and Rust-rendered inline LaTeX
SVGs. The auto-opened live worker runs in restrictive permission mode, so the
first tool call requests permission; the remaining built-in demo tools are
pre-allowed in that isolated seeded session so the demo only shows one permission
request. Answer it with the inline buttons below the prompt. Press `C-c C-c` in the chat buffer while the delayed turn is running
to test interruption. Demo-generated write/edit tool paths are unique per logical
prompt, so retrying after an abort does not collide with partially-created files.
If you manually use `C-c / -> attach` and send a prompt, the demo
provider detects the incoming media attachment, writes it under the isolated demo
environment's attachment dump directory, and responds with the saved paths instead
of entering the normal multi-tool loop. Set
`ZEROSTACK_DEMO_DELAY_MS=<ms>` to tune provider delay, set
`ZEROSTACK_BIN=/path/to/zerostack` only to override the Nix-built demo binary,
set `EMACS=/path/to/emacs` to override the graphical Emacs from the flake app, or
set `ZEROSTACK_DEMO_KEEP=1` to keep the temporary environment after exit for
debugging.

## Configuration

See [docs/CONFIG.md](docs/CONFIG.md) for config file location, accepted keys, provider
aliases, permission rules, and MCP server configuration.

## Codex Subscription Auth

Use `zerostack auth login codex` to store ChatGPT Codex subscription credentials
in `auth.json` under the zerostack config directory. `zerostack auth login codex
--device` uses the device-code flow, `zerostack auth status` shows what is
stored, and `zerostack auth logout codex` removes it.

Run subscription-backed requests with `--provider openai-codex`. Codex requests
read and refresh `auth.json` at request time, so a long-lived Emacs session
can pick up a relogin performed by a separate `zerostack auth login codex`
invocation on the next provider request.

## Skills

Zerostack discovers skills in the same prompt-list style as Pi: it injects an
`<available_skills>` block into the model context with each skill's name,
description, and `SKILL.md` path, and tells the model to use the `read` tool to
load a matching skill file. This list is omitted when tools are disabled.

Skill roots are discovered from home-level directories such as
`~/.config/opencode/skills`, `~/.opencode/skills`, `~/.claude/skills`,
`~/.pi/agent/skills`, and `~/.agents/skills`, plus project/ancestor directories
like `.opencode/skills`, `.claude/skills`, `.pi/skills`, and `.agents/skills` up
to the Git root. Each skill is a directory containing `SKILL.md` with frontmatter
including `description`; `name` is optional and defaults to the directory name.

## System prompt and context

zerostack uses one core system prompt for all tasks. Ask directly for coding,
planning, reviews, debugging, or research; there are no prompt modes to switch.
The core prompt emphasizes scope, maintainable code, verification, safety, and
concise communication. Use skills for specialized workflows, repository
instructions for project policy, and `SUFFIX.md` for personal instructions.
Security modes remain separately configurable.

The agent automatically loads `AGENTS.md` or `CLAUDE.md` from the
project root or any ancestor directory. It includes the files as versioned
session context or in the one-shot system prompt. When enabled (feature `archmd`), `ARCHITECTURE.md` is also loaded
the same way, providing high-level design context to speed up exploration.
Use `-n` / `--no-context-files` to disable all context file loading.

## Permission system

Select a permission mode with a startup flag or `mode` in the command menu:

| Mode | CLI flag | Behavior |
|------|----------|----------|
| **restrictive** | `-R` / `--restrictive` | Ask for every operation. Config rules are ignored by default (can be enabled via `permission-modes`). |
| **readonly** | `--read-only` | Allow read/grep/find_files/list_dir. Deny writes, edits, bash, and everything else. Config rules ignored by default. |
| **planwrite** | `mode` menu | Allow reads and changes to plan files. Deny other writes by default. |
| **guarded** | `--guarded` | Allow read tools. Ask for writes, edits, bash, and everything else. Config rules apply. |
| **standard** | (default) | Allow path tools (read/write/edit/list_dir) within CWD and subdirectories. Safe bash commands (ls, cat, git log, cargo check) auto-allowed. Ask for external paths and unrecognized commands. Config rules apply and override mode defaults. |
| **yolo** | `--yolo`, `yolo = true` | Allow anything no rule covers. Config rules still apply, so a deny rule denies and an ask rule asks. |

The `--dangerously-skip-permissions` flag completely bypasses all permission
checks, allowing every tool operation without any guard. This is not a mode
and cannot be toggled at runtime.

Permissions can be configured per-tool with granular glob patterns in the
config file. For example, you can allow `write **.rs` automatically while
always asking before writing to other files.

A **session allowlist** persists approved decisions for the duration of the
session, so you don't have to repeatedly confirm the same operation.

## Session commands

Use `C-c /` or `M-x zerostack-…`. The prompt accepts text literally, even if it
starts with `/` or `!`. Select `shell` to run a command and record the result.
`M-p` recalls an earlier prompt. `@` followed by a path and `TAB` completes a
file name. Select **attach** to send file contents.

While the agent is busy, `RET` queues an ordinary follow-up in the daemon.
`C-c C-q` lists the queue, pops the last item into the draft, or clears it.
`C-c C-b` opens a temporary side chat immediately, even during a turn. It uses
normal chat formatting, live activity details, tools and permission prompts.
It does not create another session. Kill the buffer to discard its history.
**Both chats work in the same directory**; file changes are not undone.
See [Commands](docs/COMMANDS.md).

Saved sessions live under `$XDG_DATA_HOME/zerostack/sessions/`. `-r` lists
sessions. `-c` opens the latest, and `--session` accepts an ID prefix or name.
The launcher uses a systemd user service when available and a separate process
group otherwise. Without a service manager, logging out can still stop processes.

## Loops

Select `loop` from the command menu to start, inspect or stop a loop.

### Headless loops via CLI

```
zerostack --loop --loop-prompt "Refactor the API" --loop-max 10 --loop-run "cargo test"
```

| Flag                   | Description                                     |
| ---------------------- | ----------------------------------------------- |
| `--loop`               | Enable headless loop mode                       |
| `--loop-prompt <text>` | Prompt for each iteration                       |
| `--loop-plan <path>`   | Custom plan file path (default: `LOOP_PLAN.md`) |
| `--loop-max <N>`       | Maximum iterations (default: unlimited)         |
| `--loop-run <cmd>`     | Validation command to run after each iteration  |

## Git worktrees

`zerostack --worktree topic` opens a session in a new branch and directory.
Use `--wt-base-dir DIR` for its parent directory or `--parallel` to generate
a branch name. You can also create worktrees with `c` on a project in the board.

`worktree-merge` checks both local checkouts for uncommitted changes and asks
for confirmation before merging into the branch checked out in the main
worktree. On conflict, abort or resolve in the main checkout. `worktree-exit`
opens a chat in the main checkout. Neither command pushes, deletes a branch,
or removes the worktree. Closing the terminal never performs Git operations.

### Local workspace hooks

A repository can define uncommitted worktree hooks in its shared Git directory:

```text
$(git rev-parse --git-common-dir)/zerostack/workspace
```

The file is sourced by Bash. An optional `prepare` function runs from the main
repository before `git worktree add`; an optional `hydrate` function runs from
the new worktree afterward. A failed `prepare` prevents creation. A failed
`hydrate` reports the created worktree path and leaves it available for
inspection.

```bash
prepare() {
    cargo install --path . --debug
}

hydrate() {
    cp -a --reflink=auto "$ZEROSTACK_REPO_ROOT/target/." target/
}
```

Both functions receive `ZEROSTACK_WORKSPACE_PHASE`, `ZEROSTACK_WORKTREE_NAME`,
`ZEROSTACK_WORKTREE_PATH`, `ZEROSTACK_REPO_ROOT`, and
`ZEROSTACK_GIT_COMMON_DIR`. The hook is local to the Git repository, shared by
all its worktrees, and is not committed. Emacs board creation runs `prepare`
synchronously, then starts `hydrate` without blocking in a visible
`*zerostack hydrate: <branch>*` asynchronous shell-command buffer.

## Supported providers

- OpenRouter (default)
- OpenAI-compatible (vLLM, LiteLLM, etc.)
- OpenAI Codex subscription (`openai-codex`)
- Anthropic
- Gemini
- Ollama

Custom providers can be configured with any base URL and API key environment
variable in the [system or personal configuration](docs/CONFIG.md#configuration-layers).

## License

GPL-3.0-only
