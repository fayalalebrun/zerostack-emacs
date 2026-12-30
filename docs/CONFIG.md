# Configuration

## Configuration layers

Zerostack applies settings in order. Later layers override earlier ones:

1. Built-in defaults, held in memory.
2. `/etc/zerostack/config.toml` on Unix, if present. Zerostack never writes it.
3. One personal file, normally `~/.config/zerostack/config.toml` on Linux.
4. `.zerostack/config.toml` in the working directory, subject to the
   [project restrictions](#project-local-config).
5. Environment-backed options (`ZS_PROVIDER`, `ZS_MODEL`) and explicit CLI
   flags. An explicit flag wins over its corresponding environment variable.

**Global** means built-in, system and personal settings together. These are
shared defaults, not enforced policy. Each host reads its own files at startup;
restart a running session daemon to pick up configuration changes.

```sh
zerostack config show       # Merged JSON, with credentials redacted
zerostack config sources    # Setting names and origins, not values
zerostack --provider anthropic config show
```

Both commands work offline without login. They report the current directory's
configuration for a new session, not a running daemon's state or a live model
catalog. Sources are file paths, `built-in`, `command line` or environment
variable names. Arrays have one source. `show` masks API keys, headers,
URLs, MCP commands, arguments and environment maps, and arbitrary request
bodies. Review names, paths and permission patterns before sharing output.

### Deploying shared defaults

For example, on NixOS:

```nix
environment.etc."zerostack/config.toml".source = ./zerostack.toml;
```

Put non-secret defaults in `zerostack.toml`:

```toml

[mcp_servers.docs]
url = "https://docs.example.org/mcp"
oauth = true
tool_timeout_secs = 60

[quick_models.fast]
provider = "openai"
model = "gpt-5.1"
```

A user who wants a longer timeout and no `fast` shortcut needs only:

```toml
[mcp_servers.docs]
tool_timeout_secs = 120

[quick_models.fast]
enabled = false
```

A later change to the shared URL or token limit still reaches that user.
Tables merge recursively by name, including individual headers and provider
settings. Scalars and arrays **replace** inherited values; `[]` clears a list
such as `board.ssh-hosts` or `agent.collect-from`. An empty table does not
clear a map. Switching between MCP `command` and `url` replaces the transport
and its options. Do not specify both in one layer. Changing the main provider
without a model selects that provider's fallback rather than inheriting an
unrelated model ID.

Use `enabled = false` on an inherited `mcp_servers`, `custom_providers` or
`quick_models` entry to disable it by name. `enabled = true` in a higher layer
restores its definition.

Keep secrets out of shared files and the Nix store. Use environment variables
or log in separately on each host. Provider and MCP OAuth credentials stay in
[private per-user storage](COMMANDS.md#cli-commands), not the layered config.

### Personal files and upgrades

If `ZS_CONFIG_DIR` is set, only that directory is used for the personal layer.
Otherwise Zerostack checks the platform config directory (`$XDG_CONFIG_HOME/zerostack`,
normally `~/.config/zerostack` on Linux, `~/Library/Application Support/zerostack`
on macOS), then the legacy data directory (`ZS_DATA_DIR` or normally
`~/.local/share/zerostack` on Linux). The first directory with a file wins;
`config.toml` beats `config.json` within each directory.

Reading configuration creates no personal file. The first explicit save creates
`config.toml` in the selected config directory. CLI and Emacs board setters
patch only the requested personal settings, never a copy of the merged config.
Existing files keep their format and unrelated settings, but saving may
reformat the file and remove TOML comments. Managed read-only files must be
edited at their source instead.

**Upgrading:** older versions generated populated personal files. Existing
values still override the system, even when equal to old defaults. Use
`zerostack config sources` to find these overrides and remove only the keys
you want to inherit. Zerostack does not guess which values you chose.

## Prompt and appearance

The core system prompt defines task scope, code quality, verification, safety,
and concise communication. Reasoning settings control model reasoning rather
than adding a generic instruction to think step by step. Repository instructions
and the user-provided `SUFFIX.md` remain part of the request context. There are
no selectable prompt modes. Describe the desired task directly; use skills for
specialized workflows. Security modes remain independent of the system prompt.

The core prompt asks the agent to answer in your language and give the main
idea first. It favors concrete observations over praise, active voice, and a
few connected paragraphs over a tutorial. It reserves headings for substantial
sections and tables for comparisons. Ask for a walkthrough when you want more
depth. These preferences do not change code, identifiers, commands, paths,
quoted text, or important qualifications and safety conditions.

Legacy prompt settings and chain configuration are ignored when reading old
config files. Existing user prompt files are left on disk but are no longer
loaded or regenerated.

Emacs faces control client appearance. The old Rust color, theme and status
bar settings no longer apply. Worktrees no longer merge on exit.

## Personal agent

`[agent]` is global-only. `host` defaults to `"localhost"`; set it to an
host enabled under `[board]` to keep your personal session and tracks on
that machine. An attached Emacs client forwards approved proposals from coding
sessions to this owner. The personal daemon on the owner runs the schedule.

On the owner, `collect-from = ["coding"]` under `[agent]` enables collection
from a trusted source while Emacs is offline. The source must also be enabled
under the owner's `[board]` and reachable via SSH **from the owner**. Collection
from other hosts is off by default. Scheduled turns use personal chat's
normal tools and permissions. The legacy `[agent.check-tools]` table is ignored.
See [Tracks](TRACKS.md) for migration and review of imported tasks.

### Telegram (optional)

Create a dedicated bot with `@BotFather`, open its private chat and press Start.
On the **personal agent owner**, add this to global `config.toml`:

```toml
[agent.telegram]
token-env = "TELEGRAM_BOT_TOKEN"
user-id = 123456789 # your numeric Telegram user ID, not the bot ID or username
```

Supply the bot token through that environment variable when starting the daemon.
Restart an existing idle daemon with `zerostack agent stop` then `zerostack agent start`.
Use only one poller and no webhook for this bot. No inbound port is needed.

Send plain text for a new prompt in the same personal conversation as Emacs.
Use Telegram's **Reply** on a pending question to answer it. Replies to unknown
or expired questions are rejected. Tool approvals remain in Emacs; a turn
waiting for approval can block later prompts. The bot accepts only the configured
user in their private chat. That account can prompt the agent with its usual
permissions. Telegram bot chats are not end-to-end encrypted: enabling this
also forwards personal replies from Emacs, questions and new track observations
(including review notices). Silent checks produce no message.

Delivery is best effort. The bounded outgoing queue and question links do not
survive restart, and failed sends are not retried. Telegram may deliver pending
incoming messages after downtime. Track history and unread flags stay independent.

## SSH hosts for the Emacs board

Remote support is off by default. To enable it, add this table to your **global**
`config.toml`. Zerostack ignores the `board` table in project-local overrides.

```toml
[board]
remote-enabled = true
ssh-hosts = ["workstation", "gpu-server", "me@build-server"]
# Optional absolute path on the local machine, for example a static Linux build:
# remote-binary = "/home/me/bin/zerostack-static"
```

Use trusted OpenSSH host aliases or `user@host` entries, never command
strings. Start an alias with an ASCII letter or digit; the remaining
characters can also include `.`, `_` and `-`. The same rule applies to both
sides of the optional `@`. Set the port, keys and jump hosts in `~/.ssh/config`.
Check access first with `ssh -o BatchMode=yes me@build-server true`. The board
does not prompt for passwords or accept unknown host keys for you.

When you open or refresh the board, Zerostack contacts **all** listed hosts.
It copies the local Zerostack executable if the host does not have a verified
copy. It does not install a system package or copy your provider credentials,
config, repositories or sessions. Press `l` on the board to [sign in on a
selected host](COMMANDS.md#login-in-emacs). The SSH login must use the same
configuration, session data and runtime directories as the daemons
that you want to attach to (`ZS_CONFIG_DIR`, `ZS_DATA_DIR`, `ZS_RUNTIME_DIR`,
or their defaults).

The remote Linux host needs `sh`, `mktemp`, `sha256sum` and permission to
run executables in the home directory. With an active systemd user manager, the
launcher uses `systemd-run`. Otherwise, it starts a separate process group.
Host policy can stop these processes at logout. The launcher runs the daemon as a
transient unit of the SSH user's systemd user manager, and that manager exits —
stopping every unit under it — when the last login session closes, unless the
account has lingering enabled. Enable it as root on that host with
`loginctl enable-linger USER`. Without it the remote daemon stops when you end the
last SSH connection, and a connection that dies while the client machine sleeps is
reaped by TCP keepalive an hour or two later. A board snapshot does not change host
policy: a host whose account lacks lingering shows `⚠ no linger` with the command to
run, and the warning disappears on the next refresh after you enable it.

On x86-64 and ARM64 Linux, the repository's Nix development shell builds a
static musl executable by default. There is no `flake.nix`; run commands in the
shell with `nix develop --file shell.nix` or `nix-shell`. Install and verify the
binary with:

```bash
nix develop --file shell.nix --command cargo install --path . --debug
nix develop --file shell.nix --command bash scripts/test-static-install.sh
```

If both machines use the same CPU architecture, leave `remote-binary` unset. The
remote host does not need Nix. A binary built outside the development shell is
dynamically linked against the build machine's glibc and Nix store; the upload
succeeds, but the remote cannot execute it because its loader is missing, and
the board shows the host as unreachable. If you use a different local build that
needs unavailable shared libraries, set `remote-binary` to the absolute path of
a compatible static local executable of the same version. See
[Remote sessions](COMMANDS.md#remote-sessions-in-emacs).

## Project-local config

A project can override the global config with `.zerostack/config.toml` in the
working directory. The file is optional. At startup it merges over the global
config: keys it sets win, tables such as `quick_models` and `mcp_servers` merge
per key, and keys it leaves out keep the global value. `[agent]`, `[board]`
and `track_propose` permission rules are global-only. `-p`, `--loop`, and
terminal and graphical Emacs sessions use the same rules. The personal agent's
working directory ignores the project override entirely, including any local
changes to MCP server definitions.

The override is trusted like the global config, so it can change the security
mode or the permission rules. zerostack prints a note on stderr when it applies
one. Commit the file to share repository defaults with the team, or add it to
`.gitignore` to keep per-machine settings out of the repository.

Unknown top-level keys in any layer print a warning. A warning means a
typo, or a key that needs a cargo feature this build does not have.

All config keys are optional. CLI flags and their environment-backed values
(such as `ZS_PROVIDER` and `ZS_MODEL`) take precedence where both exist.

### Default reasoning effort

Set the top-level `reasoning-effort` key to choose a default for supported
models. For example, in `config.toml`:

```toml
reasoning-effort = "high"
```

Use `"reasoning-effort": "high"` in JSON. A matching quick model's
`reasoning-effort` overrides the top-level value. The `--reasoning-effort`
flag overrides both. The supported levels depend on the provider and model.

On the Emacs board, select the `effort` button next to the model on the `Main:`
row to set the default for new Emacs sessions. The button shows the current
default. Select `Use zerostack defaults` to clear the Emacs override. Emacs
saves your choice in Customize. You can also use
`M-x customize-option RET zerostack-default-reasoning-effort RET`, or add this
to your Emacs configuration:

```elisp
(setq zerostack-default-reasoning-effort "high")
```

The Emacs setting supplies `--reasoning-effort` for new sessions. To override it
for one session, use `C-u M-x zerostack` and enter `--reasoning-effort low`.
Set the option to `nil` to use the zerostack configuration instead. This option
does not change the effort of an existing session.

### Configuration examples
Example (JSON):

```json
{
  "provider": "openrouter",
  "model": "deepseek/deepseek-v4-flash",
  "temperature": 0.7,
  "context_window": 128000,
  "reserve_tokens": 8192,
  "keep_recent_tokens": 10000,
  "compact_enabled": true,
  "mid_turn_compact_threshold": 0.80,
  "default_permission_mode": "standard",
  "permission-modes": ["guarded", "standard", "yolo"],
  "sandbox": false,
  "quick_models": {
    "fast": {
      "provider": "openai",
      "model": "gpt-4o-mini"
    }
  },
  "custom_providers": {
    "local-vllm": {
      "provider_type": "openai",
      "base_url": "http://localhost:8000/v1",
      "api_key_env": "VLLM_API_KEY",
      "model": "gemma4"
    },
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "api_key_env": "GATEWAY_API_KEY",
      "api_style": "completions",
      "headers": {
        "cf-access-client-id": "${CF_ACCESS_CLIENT_ID}",
        "cf-access-client-secret": "${CF_ACCESS_CLIENT_SECRET}"
      },
      "danger_accept_invalid_certs": false,
      "timeout_secs": 60
    }
  },
  "permission": {
    "*": "ask",
    "read": "allow",
    "write": {
      "**/*.rs": "allow",
      "**": "ask"
    },
    "bash": {
      "cargo test": "allow",
      "rm **": "deny"
    },
    "external_directory": {
      "/tmp/**": "allow",
      "/**": "ask"
    }
  }
}
```

The same config in TOML:

```toml
provider = "openrouter"
model = "deepseek/deepseek-v4-flash"
temperature = 0.7
context_window = 128000
reserve_tokens = 8192
keep_recent_tokens = 10000
compact_enabled = true
mid_turn_compact_threshold = 0.80
default_permission_mode = "standard"
permission-modes = ["guarded", "standard", "yolo"]

[quick_models.fast]
provider = "openai"
model = "gpt-4o-mini"

[custom_providers.local-vllm]
provider_type = "openai"
base_url = "http://localhost:8000/v1"
api_key_env = "VLLM_API_KEY"

[permission]
"*" = "ask"
read = "allow"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.external_directory]
"/tmp/**" = "allow"
"/**" = "ask"

```

Accepted top-level keys:

| Key                       | Type    | Description                                                                                                                                                                 |
| ------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider`                | string  | Provider name. Built-ins are `openrouter`, `openai`, `anthropic`, `gemini`/`google`, and `ollama`; custom provider aliases are also accepted. Default: `openrouter`.        |
| `model`                   | string  | Model name. Default: `deepseek/deepseek-v4-flash`.                                                                                                                          |
| `max_agent_turns`         | integer | Maximum agent turns per response. Default: `200`.                                                                                                                           |
| `goal_max_nudges`         | integer | Maximum automatic continuations when the active goal remains open at turn end. Default: `10`.                                                                               |
| `temperature`             | number  | Model temperature value. Only configurable via the `--temperature` CLI flag (`0.0` to `2.0`). Config-file value is parsed but not currently applied.                        |
| `extra_body`              | object  | Provider-specific JSON shallow-merged into every completion request body as a global default (e.g. OpenRouter `plugins` routing presets). A matching `quick_models` entry's `extra_body` overrides this. See Provider-specific request body parameters below. |
| `service_tier` | string | Codex subscription processing tier: `standard` or `fast`. Fast mode uses credits at a higher rate. See Codex Fast mode below. |
| `no_tools`                | boolean | Disable all tools. Default: `false`.                                                                                                                                        |
| `no_context_files`        | boolean | Disable loading global/project `AGENTS.md`, `CLAUDE.md`, and `ARCHITECTURE.md` (if `archmd` feature enabled) context files. Default: `false`.                               |
| `context_window`          | integer | Session context-window size used for status and auto-compaction. It caps the selected model's window and never raises it; a model no catalog or discovery describes keeps this value, and a model that is described falls back to `128000` when this is unset. A value of `0` disables auto-compaction. |
| `use-live-model-catalog` | boolean | Use the context window from Codex model discovery (default `true`). Set `false` to use the embedded window. This setting does not change reasoning efforts or input modalities. |
| `reserve_tokens`          | integer | Tokens to reserve before compaction is triggered. When unset globally, falls back to the active quick model's `reserve_tokens` field, then to the hardcoded default of `8192`.                                                                                                         |
| `keep_recent_tokens`      | integer | Approximate recent-token budget kept verbatim during compaction. Default: `10000`.                                                                                          |
| `max_text_file_size`      | integer | Maximum new-file content or supplied edit text in bytes. Text reads use bounded streaming windows instead of a file-size cap. Default: `1048576` (1 MB).                                                                               |
| `compact_enabled`         | boolean | Master switch for all automatic conversation compaction (both between-turn and mid-turn). Default: `true`. When `false`, nothing is ever compacted automatically.            |
| `mid_turn_compact_threshold` | number | Mid-turn compaction threshold as a fraction of the context window. Defaults to `0.80`. Honored only when `compact_enabled` is `true`. See Mid-turn compaction below. |
| `custom_providers`        | object  | Map of provider aliases to `{ "provider_type", "base_url", "api_key_env", "api_style", "headers", "danger_accept_invalid_certs", "timeout_secs" }`. `provider_type` must resolve to a built-in provider type; `api_key_env` is optional. For OpenAI providers, `api_style` selects `"responses"` or `"completions"`, `headers` sets custom HTTP headers (values support `${ENV_VAR}` expansion), and `timeout_secs` overrides the HTTP timeout. `danger_accept_invalid_certs` disables TLS verification. See the OpenAI API styles section below. |
| `permission`              | object  | Permission rules using glob patterns; see the permission config notes below.                                |
| `permission-regex`        | object  | Same structure as `permission` but patterns are interpreted as regex instead of glob.                       |
| `permission-allow`        | object  | Map of tool names to lists of glob patterns to allow. Works alongside the `permission` field. See below.    |
| `permission-ask`          | object  | Map of tool names to lists of glob patterns to prompt on. Works alongside the `permission` field. See below.|
| `permission-deny`         | object  | Map of tool names to lists of glob patterns to deny. Works alongside the `permission` field. See below.     |
| `permission-modes`        | array   | List of mode names that apply config-based rules. Default: `["guarded", "standard", "yolo"]`. Modes excluded from this list skip config rule matching entirely.             |
| `sandbox`                 | boolean | Run bash commands in the bubblewrap sandbox. Default: `false`.                                                                                                              |
| `yolo`                    | boolean | Older spelling of `default_permission_mode = "yolo"`. When `true` it selects yolo mode ahead of `default_permission_mode`; `false` leaves `default_permission_mode` in charge. |
| `default_permission_mode` | string  | Permission mode when no CLI mode flag or `yolo = true` is set. Accepts: `standard` (default), `restrictive`, `readonly`, `guarded`, `yolo`. |
| `editor`                  | string  | Editor command for `Ctrl+G` (default: `$EDITOR` env var, then `editor`, then `nano`).                                                                                        |
| `api_keys`                | object  | Map of provider names to API keys (e.g. `"openai": "sk-..."`). Used as fallback when the corresponding env var is not set.                                                   |
| `quick_models`            | object  | Map of quick-model names to `{ "provider", "model", "reserve_tokens"?, "input_token_cost"?, "output_token_cost"?, "temperature"?, "extra_body"? }`. Use `--quick-model=<name>` at startup. See Provider-specific request body parameters below for `extra_body`. |
| `subagent_models`         | array of strings | Permitted model IDs or quick-model aliases exposed as `task.model` options. The first is the default. Unknown selections are rejected. |
| `subagent_provider`       | string | Provider used for raw IDs in `subagent_models`; quick-model aliases use their own provider. |
| `mcp_servers`             | object  | MCP server map when compiled with the `mcp` feature.                                                   |
| `allow_all_mcp_calls`     | boolean | When `true`, permission checks are skipped for all MCP tool calls. Default: `false`.                                                                                   |

RTK bash wrapping is controlled by the `rtk` Cargo feature, not by runtime
configuration. Builds compiled with `--features rtk` execute every bash tool
command as `rtk bash -lc <command>` while still checking permissions against the
original command. Builds without the feature keep the historical bash execution
path. When compiled with `rtk`, the bash tool exposes a per-call `disable_rtk`
boolean so the agent can bypass RTK for commands that need raw output.

## Compaction model and summary size

Manual and automatic compaction use the active chat provider and model by
default. To send the history being summarized to a different model, add a
complete route to your personal or system config (not project config):

```toml
[compaction]
provider = "opencode-go"
model = "deepseek-v4.1-flash"
```

Choose a provider you trust with the conversation and a model with enough
context. A different provider uses its own global credentials, not the chat's
CLI key. Errors do not silently fall back to the chat model. Remove the table
to follow the chat model again.

The summarizer gets the previous summary once, plus excerpts of tool results
(up to 2 KiB each, sharing 64 KiB of output; repeated long outputs are marked).
This does not shorten user messages, assistant replies, the retained recent
history or the archived session. The prompt requests a summary of about 2,000
tokens or less, with a 4,000-token ceiling in the instructions, not a hard
output cutoff.

## Codex prompt cache diagnostics

Start the daemon or print process with `ZEROSTACK_CACHE_TRACE=1` to append
`codex-cache.jsonl` under the data directory. Off by default. This also logs
metadata for `--no-session` print jobs when explicitly enabled. Each completed
streaming Codex call records a timestamp, session UUID when available, call
index, provider token counts, tool count, serialized component sizes and the
first change compared with the previous completed request on that client.
The comparison resets on client recreation. No prompt text, media, credentials,
file paths or content fingerprints are written. Disable the variable after
sampling; the file is append-only.

`append` means all previous input items matched; `developer`, `tool_result`,
`tool_call`, etc. name the first old item that no longer matched. `options`,
`tools` and `instructions` are compared before input. `same_input_bytes` counts
serialized matching input items only, not tokens or the provider's internal
prompt. Compare `previous_input_tokens` with `cached_tokens` to spot misses;
a stable request prefix alone cannot guarantee a cache hit.

## Restricted jobs and command output

`--tools read` exposes only the read handler and its schema. Repeat `--tools`
for more names. Explicit MCP tools use their qualified names; unrestricted
sessions still use deferred discovery. Permissions apply separately. For
`-p --no-context-files` with only `read` or with `--no-tools`, the prompt omits
skills, interactive presentation, search and goal guidance; it keeps scope,
safety, the working directory, explicit files and suffix.

`bash` and `shell` results above 4,096 characters show the first 1,024 and last
2,048 characters plus a notice and a full-output path when saved. Existing
command line limits apply before this step. Model truncation policy may shorten
the excerpt further. Saved live results reuse the model-facing text on replay.

## Mid-turn compaction

Auto-compaction protects long tool-call sequences in Emacs.
After each provider call, zerostack compares the provider-reported input tokens
with `context_window`. When the ratio exceeds `mid_turn_compact_threshold`, it
stops the current run, saves its progress, compacts the history, and resumes the
same task. The threshold defaults to **0.80**. An explicit value overrides it.

A successful call below the threshold resets the recovery guard. Thus, a long
turn can compact again when context grows. If the first call after compaction
is still above the threshold, zerostack stops and reports that compaction did
not give enough space. It does not repeat compaction without limit.

If a provider rejects a request with a context-limit error, zerostack also
attempts compaction and continuation. This covers a large tool result or a
configured context window that is larger than the provider's actual limit.
If the next request fails again before a successful call below the threshold,
zerostack reports the error instead of retrying without limit. Compaction
failures do not discard the saved conversation.

- **Master switch.** `compact_enabled = false` disables automatic compaction,
  including context-limit recovery. `--no-session` also disables it.
- **Range.** Set a fraction in `(0.0, 1.0]`. An invalid explicit value disables
  the pressure check. Context-limit recovery still applies when automatic
  compaction is enabled.
- **Headroom.** Use a threshold below `1.0` to leave space for new tool results
  and output. Set `context_window` to the actual limit for your model.
- **Between turns.** Zerostack also checks whether session context exceeds
  `context_window - reserve_tokens` after a response finishes.
- **Running sessions.** Restart a persistent session to load a new binary or
  changed configuration. Installing a new binary does not update a running daemon.

```toml
compact_enabled = true            # master switch (default true)
context_window = 24576
mid_turn_compact_threshold = 0.80 # default: compact above 80% input pressure
```
## Model capabilities

For `openai-codex` and `codex`, Zerostack gets model IDs and capabilities from
the same provider response. It stores them in one account-specific discovery
cache. No Codex CLI is required. To refresh the data manually, run
`zerostack config models codex --refresh` before you start a session.

- **Context window.** The entry's `context_window` scaled by
  `effective_context_window_percent` and capped by `max_context_window`. For
example, a 500000-token window at 95% gives 475000 usable tokens. The baked
table remains the fallback when discovery does not supply a window.
  Set `use-live-model-catalog = false` to pin the baked table.
- **Output truncation.** The entry's `truncation_policy` (for example 10000
  tokens) bounds every tool result the model sees. Results are truncated in the
  middle so the head and the tail both survive. The full output is still saved to
  disk and the pointer is included in the result. This replaces per-tool caps as
  the hard ceiling; per-tool limits still apply first.
- **Input modalities.** `input_modalities` lists `text`, `image`, and `audio`.
  Image and audio attachments are costed by that class: images by tiling,
  audio by measured duration (WAV headers are parsed; other containers are
  estimated from size), documents by bytes. The estimate is stored on the
  attachment and charged to the message and the session, so compaction sees the
  real pressure a media-heavy turn creates.
- **Reasoning levels.** `supported_reasoning_levels` names the efforts the model
  accepts. `reasoning-effort = "persistent"` is only valid on a model that
  publishes that level. If no effort is set, Zerostack uses the advertised
  `default_reasoning_level` when it is valid.

### get_context_remaining

The `get_context_remaining` tool reports the remaining window from the last
provider-reported usage:

```
Context window: 500000 tokens
Used: 412000 tokens (87% of usable)
Reserved for the reply: 0 tokens
Remaining: 88000 tokens
```

Useful before a wide search, a whole-file read, or a long tool loop. When no
provider call has completed yet, the tool reports the local estimate.

### generate_image

With the `multimodal` feature (enabled by default), sessions on the Codex
route (`openai-codex` / `codex`, signed in with a ChatGPT subscription) get a
`generate_image` tool. It posts to the same Codex Images endpoint Codex uses
(`/images/generations` on the ChatGPT backend) with the subscription bearer
token from `auth.json`, so images count against the plan's image quota rather
than an API key. API-key and custom providers do not expose the tool.

The model supplies a self-contained prompt and may pass `size` (`auto` or
`<width>x<height>`), `quality` (`low`, `medium`, `high`, `auto`), `background`
(`opaque`, `transparent`, `auto`), and an output `path`. The tool requests
`gpt-image-2`; the backend may pick the final model and dimensions it reports.
Without a path it writes `generated_images/image-<id>.png`; an existing file is
never overwritten. The image is validated (PNG, JPEG, GIF, or WebP) and saved
even when the model cannot view images. When the model accepts image input, the
picture is attached to the tool result and stored in the session like other
tool media, so the reply can display it inline with a Markdown image link.

`generate_image` is checked under the `generate_image` permission key against
the output path. HTTP 403 means the ChatGPT plan does not include image access;
HTTP 429 reports a rate limit or a used-up image quota.

## OpenAI API styles and custom headers
## OpenAI API styles and custom headers

The `openai` provider (and any custom provider with `"provider_type": "openai"`)
can talk to either of rig's two OpenAI transports:

- **`responses`** — the Responses API (`/responses`). Default for
  `api.openai.com` (no `base_url`). Required for GPT-5-series models, which
  reject `max_tokens` on Chat Completions and expect `max_completion_tokens`.
- **`completions`** — the Chat Completions API (`/chat/completions`). Default
  when a custom `base_url` is set, because most OpenAI-compatible gateways
  (vLLM, LiteLLM, self-hosted) implement only this endpoint.

Set `api_style` to override the auto-detected default — for example, to force
`completions` against a gateway, or `responses` against an endpoint that
actually implements `/responses`.

Custom providers may also send arbitrary HTTP headers, which is useful for
gateways behind an auth proxy such as Cloudflare Access. Header values support
`${ENV_VAR}` expansion, so secrets stay in the environment rather than in the
config file:

```json
{
  "custom_providers": {
    "company-gateway": {
      "provider_type": "openai",
      "base_url": "https://gateway.example.com/v1",
      "api_key_env": "GATEWAY_API_KEY",
      "headers": {
        "cf-access-client-id": "${CF_ACCESS_CLIENT_ID}",
        "cf-access-client-secret": "${CF_ACCESS_CLIENT_SECRET}"
      }
    }
  }
}
```

The optional `timeout_secs` field overrides the default HTTP timeout for the
provider. TLS certificate verification can be disabled with
`"danger_accept_invalid_certs": true` (for self-signed or internal-CA
gateways) — use with care, as it makes the connection vulnerable to MITM.

## Provider-specific request body parameters

`headers` only touches HTTP headers. Some providers also accept parameters in
the JSON request *body* — for example OpenRouter's `plugins` presets that select
a routing strategy:

```json
{
  "model": "openrouter/fusion",
  "plugins": { "preset": "general-budget" }
}
```

`extra_body` injects arbitrary JSON into the completion request body. It is
shallow-merged (top-level keys win on collision) and works for **every**
provider — OpenAI, Anthropic, Gemini, Ollama, OpenRouter, and any custom
provider — not just OpenRouter. The same value is applied to the main agent and
temporary `btw` chats.

It can be set at two levels, resolved most-specific first:

1. **Per `quick_models` entry** — applies only when that model is active.
2. **Global top-level `extra_body`** — applies to every model, including the
   base `model`, unless a matching `quick_models` entry overrides it.

```toml
# Global default — applies to the base model and any model without its own value.
model = "openrouter/fusion"
provider = "openrouter"
extra_body = { plugins = { preset = "general-budget" } }

# A quick-model entry overrides the global value for that model.
[quick_models.quality]
provider = "openrouter"
model = "openrouter/fusion"
extra_body = { plugins = { preset = "quality" } }
```

In JSON:

```json
{
  "extra_body": { "plugins": { "preset": "general-budget" } },
  "quick_models": {
    "quality": {
      "provider": "openrouter",
      "model": "openrouter/fusion",
      "extra_body": { "plugins": { "preset": "quality" } }
    }
  }
}
```

Note that body parameters are **provider-specific**: a key one provider
understands may be ignored or rejected by another. Unlike `temperature`, a
global `extra_body` does not follow model switches, so prefer setting it per
`quick_models` entry — bundled with the matching `provider`/`model` — when the
parameter is tied to a specific provider.

## Codex Fast mode

For the `openai-codex` subscription provider, set the top-level processing tier:

```toml
provider = "openai-codex"
model = "gpt-5.5"
service_tier = "fast"
```

Use `--service-tier fast` to enable Fast mode for a process. Use
`--service-tier standard` to override a configured Fast mode setting.
The accepted values are `standard` and `fast` in both TOML and JSON.

Fast mode requests faster processing for the same model. It is separate from
reasoning effort and from the Codex-Spark model. **Fast mode uses subscription
credits at a higher rate.** Model availability and usage rates depend on OpenAI.
See the [Codex speed documentation](https://developers.openai.com/codex/speed/).
The setting requests a tier; it does not confirm which tier the backend used.

At startup, `--service-tier` overrides the saved session preference, which
otherwise overrides the config setting. Interactive changes then override the
startup setting. The preference is saved with the session unless `--no-session`
is set. Old sessions without a preference use the config setting.

Select `fast` in the Emacs command menu to switch processing tiers while idle.

The Emacs prompt show `fast (requested)` when enabled.
Emacs also offers
`M-x zerostack-fast-mode` and `C-c /` → `fast` (Hydra key `f`). These indicators
report the requested mode, not a tier confirmed by the backend. Cost estimates do
not apply a Fast mode billing multiplier.

An explicit setting overrides `extra_body.service_tier`: `fast` sends
`"priority"`, and `standard` removes that field. When no typed setting is present,
existing `extra_body` behavior remains unchanged. There is no per-quick-model
typed tier setting.

Fast mode applies to main-agent turns, including print and loop turns. A
`btw` chat inherits the current selection when opened. This typed setting
does not affect compaction or explore agents.
Process-isolated task subagents explicitly use standard processing, even when the parent or global
config selects Fast mode. This avoids an implicit increase in their credit use.

## Permissions

Permission actions are lowercase strings: `allow`, `ask`, or `deny`. Each tool
rule can be a single action or an object mapping patterns to actions. Supported
permission tool keys are `bash`, `read`, `write`, `edit`, `generate_image`,
`grep`, `find_files`, `list_dir`, `todo_write`, `code_search`, `track_propose`,
`track_create` and `track_update`. MCP-backed tools are checked under
`mcp_tool:{server_name}:{tool_name}`. Use `"*"` for the default action,
`external_directory` for absolute-path rules outside the working directory. If
`bash` is omitted, zerostack installs its built-in safe bash allow/deny rules.

Track mutations ask by default in standard mode. `track_propose` can send data
from the coding machine to the personal agent, so even `yolo` alone doesn't
authorize it. An explicit `track_propose = "allow"` in the source's global
`[permission]` grants unattended proposals in modes that apply those rules.
Use this only if you trust the source to send drafts without your review. Use
`"deny"` to block the tool. Rules match the tool's serialized JSON arguments.
These permissions don't grant any scheduled investigation tools.

There are two config fields for controlling permissions by pattern:

- **`permission`** — patterns are treated as globs (e.g. `**/*.rs`, `src/**`).
- **`permission-regex`** — same structure as `permission`, but patterns are
  treated as regular expressions (e.g. `.*\.rs$`, `^src/`). Regex patterns are
  unanchored — use `^` and `$` to match the full input.

Both fields can be used together; rules from both are merged. If both define a
default action (`"*"`), the glob default takes precedence.

As a TOML-friendly alternative to the nested `permission` object, you can use
`permission-allow`, `permission-ask`, and `permission-deny` at the top level.
Each is a map from tool name to a list of glob patterns. These work side by
side with the `permission` field and are especially convenient in TOML configs:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

In JSON:
```json
{
  "permission-allow": {
    "read": ["src/**", "tests/**"]
  },
  "permission-ask": {
    "bash": ["rm **"]
  },
  "permission-deny": {
    "write": ["/etc/**", "/usr/**"]
  }
}
```

A `permission-regex` example in JSON:

```json
{
  "permission-regex": {
    "*": "ask",
    "read": {
      "\\.md$": "allow",
      "\\.rs$": "ask"
    },
    "bash": {
      "^cargo (test|check|build)$": "allow",
      "^rm ": "deny"
    }
  }
}
```

When compiled with the `veles` feature, the read-only `code_search` tool provides
hybrid, semantic, and BM25 repository search. Its optional `path` argument
scopes results to a relative or absolute file/directory; absolute external paths
use normal external-directory permission checks. It refreshes its persistent index
on each call and stores it outside the repository under
`$XDG_CACHE_HOME/zerostack/veles/<repository-id>/`. Git worktrees use the
canonical Git common directory as their repository identity, so they share the
same cache. The first call downloads Veles' embedding model into the standard
Hugging Face cache.

When compiled with MCP support, `mcp_servers` accepts command-based and URL-based
servers:

```json
{
  "mcp_servers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": {}
    },
    "remote-search": {
      "url": "https://example.com/mcp",
      "headers": {
        "authorization": "Bearer token"
      },
      "connect_timeout_secs": 30,
      "discovery_timeout_secs": 30,
      "tool_timeout_secs": 300
    }
  }
}
```

Each server accepts `connect_timeout_secs`, `discovery_timeout_secs`, and
`tool_timeout_secs`. Their defaults are 30, 30, and 300 seconds respectively.
Set a timeout to `0` to disable it for that server; this is useful for tools that
legitimately run longer than five minutes.

MCP tools are discovered locally on demand, independently of the provider.
Initially the model receives only `mcp_search_tools`, with connected server names
and tool counts, rather than every external tool's schema. Search accepts action
keywords or an exact original tool name, plus an optional exact `server` filter.
Up to five matching tools become directly callable with their full input schemas
on the next model turn. Further searches accumulate available tools while their
successful discovery results remain in conversation history; compaction that
removes those results requires rediscovery. Saved sessions restore discovery
from retained results, and rebuilt agents use the current server catalog.

Exposed names include the server, original tool name, and a stable identity
suffix to distinguish tools with the same name across servers. Calls still use
the original MCP tool name and retain existing permission rules, OAuth, and
timeouts. Search results contain brief descriptions, not copies of schemas.

Servers may send usage instructions with their handshake (`instructions` in the
initialization result, or in the 2026-07-28 `server/discover` result). Zerostack
sends them to the model as the `mcp_instructions` context section, labelled per
server and ordered by server name, rather than in the system prompt. The section
is fingerprinted like repository context, so a server's text reaches the model
once and is replaced only when it changes. Text is capped per server, and the
section states that it comes from the servers, not from the user. A server that
sends no instructions contributes nothing.

With the `multimodal` feature, MCP tools can return PNG, JPEG, WebP, and static
GIF images as image content for models that accept images. Zerostack validates
and limits image payloads. It replaces invalid or oversized images with a short
text notice. Builds without `multimodal` also return a notice instead of image
data.

MCP tool schemas with missing types are normalized before being sent to the
model, including schema-valued `additionalProperties` used by Notion tools.
An explicit union of all JSON types preserves unrestricted values; existing
types, references, composition, constraints, and tool arguments are unchanged.
Rig 0.44 sends OpenAI Responses function tools in non-strict mode without
forcing optional properties into `required`. Linear arguments such as
`statusUpdateType` and `customView` can therefore be omitted rather than filled
with placeholders. Codex requests retain explicit non-strict mode for tools
with open-ended `additionalProperties`.
Codex tool schemas also omit unsupported `format: "uri"` annotations used by
Linear; the MCP server remains responsible for validating tool arguments.

### Diagnosing pending MCP requests

To identify where a request is waiting, enable MCP diagnostics and capture
stderr:

```sh
RUST_LOG=zerostack::mcp=debug zerostack 2>mcp.log
```

The log records `started`, `still pending`, and `finished` events with an
operation ID, server, tool, elapsed time, and phase: `connect`, `reconnect`,
`list_tools`, `permission`, or `call_tool`. Pending events repeat every 30
seconds until the configured deadline. A `call_tool` event that remains pending
identifies a long-running server tool; `connect` or `list_tools` instead
identifies startup or discovery. On expiry, the operation returns a timeout
error rather than blocking the agent indefinitely.

### OAuth for URL servers

URL-based servers can authenticate with OAuth 2.0 (authorization code + PKCE).
Add an `oauth` field. Use `true` for defaults (dynamic client registration, no
extra scopes), or an object for explicit settings:

```json
{
  "mcp_servers": {
    "my-oauth-server": {
      "url": "https://example.com/mcp",
      "oauth": true
    },
    "scoped-server": {
      "url": "https://api.example.com/mcp",
      "oauth": {
        "scopes": ["read", "write"],
        "client_id": "pre-registered-client-id",
        "redirect_port": 8970
      }
    }
  }
}
```

OAuth fields (all optional):

| Field           | Default                        | Description                                                              |
| --------------- | ------------------------------ | ------------------------------------------------------------------------ |
| `scopes`        | none                           | Scopes to request during authorization.                                  |
| `client_id`     | dynamic registration           | Pre-registered client id. When omitted, the client registers on the fly. |
| `redirect_port` | `8970`                         | Loopback port for the redirect URI `http://127.0.0.1:<port>/callback`.   |

Press `l` on the board for a global server, or use `C-c /` → `login` in a
session. You can also use `mcp-login` and enter the name directly. Review
the website and open the link **on the machine running Emacs**. Emacs listens
on `127.0.0.1` for up to five minutes; `redirect_port` must be free on that
machine and between 1024 and 65535. For remote logins Emacs relays only the
matching callback request line over SSH. No SSH port forwarding is required.

The selected host exchanges the code and stores the token privately under
`<data_dir>/mcp-oauth/<server>.json` (mode 0600 on Unix). An in-session login
reconnects that session's MCP client. Later sessions reuse the refresh token
without a browser. Processes sharing the data directory use `<server>.lock`
to serialize refreshes. Each process reloads the credentials after acquiring
the lock so it uses the latest rotated token. Leave the lock file in place;
the operating system releases the lock when the process exits.
Use `mcp-logout` to remove a stored token. A server with OAuth enabled but
no stored token fails to connect until you log in. OAuth callbacks preserve the
RFC 9207 `iss` parameter for issuer validation, including servers such as Linear
that require it.

The authorization server may live on a private address (a LAN name or a
Tailscale `100.64.0.0/10` address). zerostack allows private addresses for the
metadata lookups, because the server URL comes from your own config. Link-local
and other reserved ranges stay rejected.

## Status signals

Pass `--status-socket <path>` to report run state to an external supervisor over
that Unix domain socket. The message set, ordering guarantees, and listener
rules are in [STATUS_SIGNALS.md](STATUS_SIGNALS.md). There is no config-file key
for this: the socket path is per process, and the flag is the only way to set
it.

## TOML configuration

The system and project layers use TOML. The personal layer also supports
legacy JSON. See [personal files and upgrades](#personal-files-and-upgrades).

TOML is especially well suited for zerostack's permission rules and structured
settings. Hyphenated keys such as `permission-regex`, `permission-allow`,
`permission-ask`, and `permission-deny` are idiomatic in TOML and avoid deeply
nested tables:

```toml
permission-allow = { read = ["src/**", "tests/**"] }
permission-ask = { bash = ["rm **"] }
permission-deny = { write = ["/etc/**", "/usr/**"] }
```

For more complex configurations, explicit TOML tables provide clear structure:

```toml
[permission]
"*" = "ask"

[permission.bash]
"cargo test" = "allow"
"rm **" = "deny"

[permission.write]
"**/*.rs" = "allow"
"**" = "ask"
```

### Key naming in TOML

All top-level keys use kebab-case when they contain hyphens (e.g.
`permission-allow`, `allow-all-mcp-calls`). Simple keys use the same name as
their JSON counterpart. Quoted keys (`"*"`, `"**"`) are required when the key
contains special characters like `*` or `/`.

## File Tools and Edit System

Hashedit is the only edit system. The read tool returns a file CRC header and
lines with `N|TAG` references. SEARCH/REPLACE editing is removed.

### Read

Text reads return a continuous window with a source-text budget of approximately
9,000 bytes, plus headers and repository instruction reminders. `offset` and
`limit` must be positive. The default line limit is unchanged. A truncated window
reports the continuation offset. Very long lines return a labeled UTF-8-safe
preview; their tags still cover the complete line. Do not treat a preview as the
full source line.

Large text files are scanned with bounded memory to compute the whole-file CRC.
Small requested windows still require a complete scan. Images retain their
separate size and format validation, including images without a filename extension.

### Create

`write` creates new files only. It creates parent directories and refuses existing
files, directories, and symlinks, including dangling symlinks. It publishes a
complete temporary file with an atomic no-clobber hard link. Filesystems without
hard-link support fail safely; there is no overwrite fallback. A successful
creation returns the file CRC.

For an existing file, use `edit`. Do not delete and recreate it to perform a rewrite.

### Edit

Use `line: "N|TAG"` for one line. Use two newline-separated endpoint references
in `lines` for an inclusive range. Full tagged lines remain accepted. Lists longer
than two references must be contiguous. Replacement and deletion ranges must
ascend and must not overlap. One insertion may share the start or end boundary
of a replacement or deletion. At a shared start, inserted text appears before
the replacement text, regardless of request order. Insertions inside a range
and multiple insertions at the same position are rejected. Replacing an empty
line is still a replacement, not an insertion. All references describe the file
before the call.

```json
{
  "path": "src/example.rs",
  "file_crc": "01234567",
  "edits": [
    {"line": "42|89abcdef", "text": "replacement line"},
    {"lines": "50|12345678\n60|abcdef01", "text": "replacement range"}
  ]
}
```

The CRCs and references above are illustrative. Copy actual values from `read`
or a previous successful `edit` result.

Each operation requires `text`. The optional `operation` selects:

| Operation | References | Behavior |
|---|---|---|
| `replace` (default) | One line or a range | Replace line content. Empty text clears content but retains the boundary newline. |
| `delete` | One line or a range | Remove complete lines, including their line endings. Requires empty text. |
| `insert_before` | One line | Insert non-empty text before the anchor. |
| `insert_after` | One line | Insert non-empty text after the anchor. |
| `append` | None | Append non-empty text. Works for an empty file. |

Insertions ensure a terminating newline and preserve any additional trailing
newlines in the supplied text. Append and insert-after add a separator when the
existing final line has no newline. Targeted edits preserve untouched bytes,
including mixed LF/CRLF endings. Inserted text uses the boundary line's ending.
Non-UTF-8 files and malformed operations are rejected before mutation.

For exact whole-file replacement, provide `content` instead of `edits`:

```json
{"path": "small_config.toml", "file_crc": "01234567", "content": "complete replacement\n"}
```

Whole-file replacement requires the expected CRC and writes the supplied content
exactly. Do not supply both `content` and `edits`. The configured
`max_text_file_size` bounds the supplied replacement text, not the size of an
existing file used for targeted edits.

Successful edits return the new CRC, changed-result locations, and a bounded
confirmation excerpt with fresh line references. Unchanged edits return an
explicit no-op result without replacing the file.

### Mutation guarantees

File tools share a cross-process advisory lock by canonical target path. Lock
files remain under `$XDG_CACHE_HOME/zerostack/file-locks` (normally
`~/.cache/zerostack/file-locks`). Keep them while agents are running. All edit
operations are validated before atomic replacement. Edits recheck the raw source
bytes and target path before publication. Existing permission bits are preserved.
Tokio writes are flushed before publication; this does not add power-loss `fsync`.

CRC-32 detects ordinary stale content; it is not a cryptographic integrity check.
Shell commands, formatters, and external editors do not acquire the tool lock.
An external write can still race the final check and replacement. There are no
multi-file transaction or power-loss durability guarantees.

## Persistent mode

`persistent` is a reasoning effort, not a separate mode. Select it like any other
effort:

```sh
zerostack --reasoning-effort persistent
```

To set the default in the top-level configuration:

```toml
reasoning-effort = "persistent"
```

The Codex model list controls which choices appear. Zerostack keeps the choice
in the session. It translates two choices when it sends a Responses request:

- `persistent` sends `reasoning.effort = "disabled"`. Zerostack adds the
  model's `model_messages.persistent_instructions` as a developer message in
  `<persistent_mode>` tags. An empty string suppresses this message. If the
  model supplies neither standing instructions nor a turn budget, Zerostack
  uses the built-in budget instructions.
- `ultra` uses `multi_agent_reasoning_effort` if the model supports that value
  and it is not `ultra`. Otherwise, Zerostack selects `max` if available, then
  the last advertised effort other than `ultra`, then `medium`. If the `task`
  tool is available, Zerostack adds delegation guidance. It uses the model's
  mode hint, proactive instructions, or built-in guidance in that order.

If discovery returns `model_messages.persistent_turn_budget`, each root turn
starts its own clock. Zerostack adds `budget_seconds` to the start time and
replaces `{{ deadline }}` in `deadline_template` with the UTC deadline. It
sends the budget instructions and the deadline in a separate developer message.
Retries and compaction keep the same clock. Subagents get no new root budget.

If `refresh_interval_seconds` is positive, the first model request at or after
that interval renews the deadline from the current time. A long sleep causes
one renewal. A missing, null, or zero interval keeps the deadline fixed.
The deadline guides the model. It does not change run limits, start a timer
in the background, or restart a finished turn.

The following settings apply only to the built-in fallback:

```toml
[persistent]
budget-seconds = 1800    # default
refresh-seconds = 300    # default, clamped to 30..=budget
```

| Key | Meaning |
|---|---|
| `persistent.budget-seconds` | Time for one root turn. Minimum `60` |
| `persistent.refresh-seconds` | How often the model re-states plan and progress. Clamped to `30..=budget-seconds` |

The built-in instructions specify the total budget, the deadline as Unix seconds, the refresh cadence, the
instruction to keep the todo list current so a dropped turn can resume, the
`sleep` tool, and the instruction to stop starting new work near the deadline.
The deadline is absolute, not a countdown: a figure computed when the prompt was
built would go stale, and a stale countdown is worse than a time the model can
compare against a clock it reads from a tool.

Zerostack does not save these developer messages in the session. A new turn
uses its own budget. Other reasoning efforts send no persistent instructions.

## Hindsight memory

Persistent Emacs sessions can read and write
[Hindsight](https://hindsight.ai) coding-agent memory. Zerostack has no memory
settings of its own: it reads the shared coding-agent configuration at
`~/.hindsight/coding-agent.json` (or the file `HINDSIGHT_CONFIG` names), the
same one the Hindsight plugin uses for Claude Code, Codex and opencode, so the
bank is shared across agents on a repository.

Layers, later wins per field: built-in defaults, `HINDSIGHT_*` environment
variables (fallback for containers and CI), the file's top level, its
`harnesses.zerostack` section, its `paths.<prefix>` section for the working
directory (longest prefix wins) and its `banks.<bank id>` section. There is
deliberately no project-local memory config: a repository cannot steer memory
by carrying a file.

What the daemon does:

- **First prompt of a session** — one synthesized `reflect` over the bank with
the prompt as the goal (`autoInject: "reflect"`, the default), bounded by
`reflectTimeoutMs` (default 15 s). On a failed or timed-out reflect it falls
back to a raw recall within `injectTimeoutMs` (default 5 s). `autoInject:
"recall"` skips the synthesis; `"none"` disables automatic injection;
`"pages"` behaves as `"recall"` and `"thoughts"` as `"reflect"` here.
- **The injected block** arrives as the hidden, fingerprinted
`<hindsight_memory>` context section: it states its provenance, tells the model
to ignore memory that does not apply, that the record never assigns work, and
to attribute what it uses. It is sent once and re-emitted after compaction,
which resets the session to its first prompt.
- **Later prompts** do not fetch again unless `autoInjectEveryTurns` is set for
a `recall` source.
- **Turn end** writes the user prompt and the final assistant reply back to
the bank, in the background: through the sessions API
(`POST /v1/default/banks/{bank}/sessions/{id}`) as the same
`conversation:<session id>` document the plugin writes, or as one append-mode
retain to `/memories` when the server predates sessions (404/405) or
`sessionsApi` is false. `retainSessions: false` stops the write-back only;
recall keeps working. A server with no session API is remembered per session,
and pending messages persist on the session until a write-back succeeds.
- **Skipped sessions** — `btw` chats, `task` subagents, read-only attach servers
and `--no-session` runs neither inject memory nor write it back.

Shared settings read from the file (all optional): `apiUrl` (default
`https://api.hindsight.ai`; keyless Cloud stays off), `apiToken`, `apiTokenEnv`,
`apiHeaders`, `serverMode` (`daemon` derives `http://127.0.0.1:{apiPort}`),
`apiPort`, `disabled`, `bankId`, `dynamicBankId`, `bankIdTemplate` (default
`coding-agent::{gitProject}`), `mapPathToBank`, `resolveWorktrees` (default
true), `optInOnly`, `optInPaths`, `requireGitRepo`, `autoInject`,
`autoInjectEveryTurns`, `reflectTimeoutMs`, `injectTimeoutMs`, `reflectBudget`,
`recallOptions`, `recallTags`, `recallTagsMatch`, `retainTags`, `retainContext`,
`sessionsApi` (default true) and `retainSessions` (default true). A
`harnesses.zerostack` section overrides any of them for zerostack alone.

Bank ids follow the repository: `<template>` with `{gitProject}` (worktree-aware
main-repository name, so linked worktrees share one bank), `{project}`,
`{harness}` (`zerostack`), `{channel}`, `{user}`, `{gitOwner}`,
`{gitRepoFullName}` and `{repoUrl}`; unknown placeholders become `unknown`. A
probe that fails skips the session instead of guessing a bank. `retainTags`
supports the same placeholders; `source:` and `harness:` prefixes are reserved
for the built-in `source:chat` and `harness:zerostack` attribution.

Zerostack does not seed a cold bank from git history, run the codebase survey,
or register the `hindsight_*` page tools: another agent using the same bank
keeps those current, and zerostack's own write-back grows it.

A shared config that exists never fails silently. When memory cannot run for
a session — invalid JSON, `disabled`, keyless Cloud, `optInOnly` excluding the
directory, `requireGitRepo` outside a repository, a failed git probe, no
derivable bank, or both `autoInject` and `retainSessions` off — the daemon
appends one muted transcript line saying why, and repeats it only if the
reason changes. A failed memory request (unreachable server, rejected token,
timeout) shows the same kind of line with the error. A directory with no
shared config stays silent, as do `btw` chats, subagents, read-only attaches
and `--no-session` runs.

The client shows the work while it runs: the prompt status line carries
`hindsight reflect 3s` (or `recall`, or `saving` for a turn's write-back)
from the moment the request leaves the daemon until it answers, and the
attached client keeps the elapsed seconds ticking. `reflect` can wait out
its whole timeout before the recall fallback runs, so the wait is visible
rather than silent. The daemon publishes the operations in flight
(`(event :type memory-activity :ops ("reflect"))`) and repeats them in the
`status` response, so a client that attaches mid-request still shows them.

Every request also leaves one line in `hindsight-timings.jsonl` under the
data directory (append-only, trimmed to the newest 4,000 records past
512 KiB) with the op, the outcome (`ok`, `timeout`, `http <status>` or
`error`), the measured milliseconds and the timeout that bounded it.
`zerostack memory timings` prints per-op counts and p50/p90/max next to the
ceiling, and the newest records; `--json` prints the records themselves.

Each fetch and each write-back also shows up in the transcript as a
tool-style row (`◈ hindsight(15.0s) reflect → 3.4 KB in context`,
`◈ hindsight(36ms) save → 2 messages, 2.1 KB`) that opens its details: the
bank, the duration, the exact query sent (after a fallback, both the reflect
goal that failed and the recall query that answered) and, for an injection,
the full text the model received in the `<hindsight_memory>` section, or for
a save the messages that went back. The rows are not session messages, so
they never reach the model as history; they are kept as traces on the
session (the newest 200) and drawn again when a transcript is rebuilt, and
their detail files live under `<data_dir>/archive-activity`.

## Interactive HTML in Emacs

HTML is on by default in graphical Emacs with WebKit xwidgets. It runs
agent-written JavaScript on the client. To disable it, set:

```elisp
(setq zerostack-enable-html nil)
```

Run `M-x zerostack-attach` after you change the setting. The next agent turn
has both tools if a compatible client is attached. If several clients enable
HTML, the last one to attach receives the requests.

For explanations, the agent should use Markdown whenever it conveys the same
information. Tables, lists of events, code, and equations belong in the chat,
not in a widget. A different color, a grid of cards, or a button that reveals
another row does not make a table a figure.

Even a short answer can include a demonstration. For example, a list of start
and end times belongs in Markdown. To show how two jobs overlap, the agent
can draw them on a common time axis and let you move one job. A static drawing
also works when its geometry conveys the idea. The agent should keep the prose
outside the figure and skip publication if the preview adds only styling.
These are instructions to the model, not restrictions on the HTML client.

Emacs limits the page width to the conversation width in character columns
or the available pane width, whichever is smaller. It uses the light or dark
color scheme of the Emacs frame. In the conversation, press `C-c C-f` to expand
the inline widget. Press it again to restore the previous layout.

- `html_preview` takes a self-contained HTML document (maximum 256 KiB).
  Set `width` to a positive number of columns to test another layout.
  The report includes the effective columns, viewport size, document size,
  and `horizontalOverflow`.
  Set `capture_after_ms` to sample a frame after page load (0 to 5000 ms,
  default 650). The page continues to run during capture.
  Emacs runs it offscreen. Only the agent gets the preview. Use inline CSS,
  inline JavaScript, and data images. The content policy restricts external
  resources. The agent gets a report with layout measurements, the WebKit device pixel ratio,
  text, and initial script errors. WebKit also renders a PNG from the live DOM
  for models that accept images. It does not capture your desktop. The PNG
  can differ from the live pane for animations and browser-specific controls.
  If export fails or the PNG exceeds 3 MiB, the agent still gets the report.
  A successful preview returns a `preview_id`. The agent can reuse the eight
  most recent distinct documents in the current turn.
- `html_render` takes the `preview_id` instead of asking the model to write the
  same document twice. For example, `{"preview_id":"0123456789abcdef"}` publishes
  that exact source. To change it, preview the revision and use its new ID.
  Direct calls can still supply `html` instead (same size limit). Supply only
  one of the two. Both paths check render permissions on the full source.
  Set `title` for the widget tooltip (optional, 1 to 200 characters).
  Each call loads a fresh document and inserts it inline at the left edge of the conversation.
  The widget grows and shrinks with the document without changing its width.
  Neomacs applies height changes on redisplay. Other Emacs builds also check
  the height every 250 ms while the conversation is visible.
  Documents taller than 4096 CSS pixels scroll inside the widget to limit memory use.
  Only the source is reused, not the preview width, delay or JavaScript state.
  When you reopen a session, Emacs loads each completed render when its row
  becomes visible. It runs the saved HTML and JavaScript with the current
  theme and keyboard controls. It does not restore slider values or other
  runtime state. It skips previews and incomplete or failed renders.
  Disable HTML before opening an untrusted session to show text labels only.

Press `C-c i` to control the latest inline document from the keyboard.
To select an earlier document, put point on it and press `RET`. The mode
line shows `HTML`. An outline marks the selected control.

| Key | Action |
| --- | --- |
| `TAB` / `Shift-TAB` | Select the next or previous control. |
| Left / Right | Adjust a slider, number, or list selection. |
| Shift + Left / Right | Adjust by ten steps. |
| `e` | Enter a value in the minibuffer for a slider, number, or text field. |
| `SPC` / `RET` | Activate a control, or expand or collapse a section. |
| `C-g` | Return to normal conversation keys. |

Tab includes disclosure headers (`<summary>`), common ARIA controls, and elements
with a nonnegative `tabindex`. Positive values come first. Hidden, disabled, and
inert controls are skipped. Expand a section to reach the controls inside it.
Custom controls must handle clicks or arrow keys. These keys do not simulate
mouse gestures on a canvas. After you load the updated client, render a new document to use
the controls.

The client reads the active Emacs faces when it loads a document. Preview
and render use the same style sheet. It sets 8 px of vertical padding, the conversation
font, code and heading styles, and focus outlines. A document can override
these defaults. Use `var(--foreground)` and `var(--background)` for text and
background. Use `--card`, `--border`, `--radius`, `--muted-foreground`,
`--primary`, `--accent`, `--success`, `--warning`, and `--destructive` for
controls and status. Charts can use `--chart-1` through `--chart-6`.
Use `--font-body`, `--font-mono`, or `--font-sans` for text.

WebKit preserves the WebGL drawing buffer for previews. This can increase
GPU memory use. The snapshot copies animated styles and canvas images.
A direct `html_render` call does not request buffer preservation or take a
snapshot.

[Compare Emacs and preview images](html-preview-comparison.png). The test
paused the animations to compare the same frame in Neomacs and the PNG.
