# Configuration

zerostack reads an optional config file. It supports both JSON and TOML
formats. The file is resolved by priority:

- If `ZS_CONFIG_DIR` is set: `$ZS_CONFIG_DIR/config.toml` or `$ZS_CONFIG_DIR/config.json`
- Otherwise: `~/.config/zerostack/config.toml` or `~/.config/zerostack/config.json`
- Otherwise: `~/.local/share/zerostack/config.toml` or `~/.local/share/zerostack/config.json`

If a `config.toml` exists at a higher priority, it is used. If neither exists
at any priority, a default `config.toml` is created in the lowest-priority
directory (`~/.local/share/zerostack/`). On macOS the XDG config path above
resolves to `~/Library/Application Support/zerostack/`.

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
config files and are omitted when saving. Existing user prompt files are left
on disk but are no longer loaded or regenerated.

Themes are loaded from multiple sources, with later sources overriding earlier
ones for same-named files (priority low to high):
1. Embedded at compile time
2. `~/.local/share/zerostack/themes/` (global, user-level)
3. `themes/` (project-local, relative to CWD)

If `ZS_CONFIG_DIR` is set, it overrides the data directory for the config file
location only (themes still use `ZS_DATA_DIR` / the default data
dir). Set `ZS_CONFIG_DIR` when you want the config in a separate path from the
data files.

## SSH hosts for the Emacs board

Remote support is off by default. To enable it, add this table to your **global**
`config.toml`. Zerostack ignores the `board` table in project-local overrides.

```toml
[board]
remote-enabled = true
ssh-hosts = ["workstation", "gpu-server"]
# Optional absolute path on the local machine, for example a static Linux build:
# remote-binary = "/home/me/bin/zerostack-static"
```

Use trusted OpenSSH host aliases, not `user@host` or command strings. Start
an alias with an ASCII letter or digit. The remaining characters can also
include `.`, `_` and `-`. Set the user, port, keys and jump hosts in
`~/.ssh/config`. Check access first with `ssh -o BatchMode=yes workstation true`.
The board does not prompt for passwords or accept unknown host keys for you.

When you open or refresh the board, Zerostack contacts **all** listed hosts.
It copies the local Zerostack executable if the host does not have a verified
copy. It does not install a system package or copy your provider credentials,
config, repositories or sessions. Set up provider access on each host. The SSH
login must use the same session data and runtime directories as the daemons
that you want to attach to (`ZS_DATA_DIR`, `ZS_RUNTIME_DIR`, or XDG defaults).

The remote Linux host needs `sh`, `mktemp`, `sha256sum` and permission to
run executables in the home directory. To launch sessions, it also needs
`systemd-run` and an active systemd user manager.

On x86-64 and ARM64 Linux, the repository's Nix development shell builds a
static musl executable by default. If both machines use the same CPU
architecture, leave `remote-binary` unset. The remote host does not need Nix.
If you use a different local build that needs unavailable shared libraries,
set `remote-binary` to the absolute path of a compatible local executable of
the same version. See [Remote sessions](COMMANDS.md#remote-sessions-in-emacs).

## Project-local config

A project can override the global config with `.zerostack/config.toml` in the
working directory. The file is optional. At startup it merges over the global
config: keys it sets win, tables such as `quick_models` and `mcp_servers` merge
per key, and keys it leaves out keep the global value. Every mode reads it, so
`-p`, `--loop`, and Emacs session daemons apply the same override as the
terminal UI.

The override is trusted like the global config, so it can change the security
mode or the permission rules. zerostack prints a note on stderr when it applies
one. Commit the file to share repository defaults with the team, or add it to
`.gitignore` to keep per-machine settings out of the repository.

Unknown top-level keys in either config file print a warning. A warning means a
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
  "max_tokens": 16384,
  "temperature": 0.7,
  "context_window": 128000,
  "reserve_tokens": 8192,
  "keep_recent_tokens": 10000,
  "compact_enabled": true,
  "mid_turn_compact_threshold": 0.80,
  "deny_repeated_reads": false,
  "default_permission_mode": "standard",
  "permission-modes": ["guarded", "standard", "yolo"],
  "show_tool_details": 3,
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
    },
    "doom_loop": "ask"
  }
}
```

The same config in TOML:

```toml
provider = "openrouter"
model = "deepseek/deepseek-v4-flash"
max_tokens = 16384
temperature = 0.7
context_window = 128000
reserve_tokens = 8192
keep_recent_tokens = 10000
compact_enabled = true
mid_turn_compact_threshold = 0.80
edit_system = "hashedit"
default_permission_mode = "standard"
permission-modes = ["guarded", "standard", "yolo"]
show_tool_details = 3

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

permission.doom_loop = "ask"
```

Accepted top-level keys:

| Key                       | Type    | Description                                                                                                                                                                 |
| ------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider`                | string  | Provider name. Built-ins are `openrouter`, `openai`, `anthropic`, `gemini`/`google`, and `ollama`; custom provider aliases are also accepted. Default: `openrouter`.        |
| `model`                   | string  | Model name. Default: `deepseek/deepseek-v4-flash`.                                                                                                                          |
| `max_tokens`              | integer | Maximum response tokens. Default: `16384`.                                                                                                                                  |
| `max_agent_turns`         | integer | Maximum agent turns per response. Default: `200`.                                                                                                                           |
| `goal_max_nudges`         | integer | Maximum automatic continuations when the active goal remains open at turn end. Default: `10`.                                                                               |
| `temperature`             | number  | Model temperature value. Only configurable via the `--temperature` CLI flag (`0.0` to `2.0`). Config-file value is parsed but not currently applied.                        |
| `extra_body`              | object  | Provider-specific JSON shallow-merged into every completion request body as a global default (e.g. OpenRouter `plugins` routing presets). A matching `quick_models` entry's `extra_body` overrides this. See Provider-specific request body parameters below. |
| `service_tier` | string | Codex subscription processing tier: `standard` or `fast`. Fast mode uses credits at a higher rate. See Codex Fast mode below. |
| `no_tools`                | boolean | Disable all tools. Default: `false`.                                                                                                                                        |
| `no_context_files`        | boolean | Disable loading global/project `AGENTS.md`, `CLAUDE.md`, and `ARCHITECTURE.md` (if `archmd` feature enabled) context files. Default: `false`.                               |
| `context_window`          | integer | Session context-window size used for status and auto-compaction. When unset, auto-detected from the selected model's catalog entry; falls back to `128000` if the model is not in the catalog. A value of `0` disables auto-compaction. |
| `use-live-model-catalog` | boolean | Use the context window from Codex model discovery (default `true`). Set `false` to use the embedded window. This setting does not change reasoning efforts or input modalities. |
| `reserve_tokens`          | integer | Tokens to reserve before compaction is triggered. When unset globally, falls back to the active quick model's `reserve_tokens` field, then to the hardcoded default of `8192`.                                                                                                         |
| `keep_recent_tokens`      | integer | Approximate recent-token budget kept verbatim during compaction. Default: `10000`.                                                                                          |
| `max_text_file_size`      | integer | Maximum new-file content or supplied edit text in bytes. Text reads use bounded streaming windows instead of a file-size cap. Default: `1048576` (1 MB).                                                                               |
| `deny_repeated_reads`     | boolean | Legacy name: show a short warning for a repeated, unchanged text window. Reads always remain permitted. Tracks successful reads by canonical path and file CRC. Default: `true`.                     |
| `show_cost_always`        | boolean | Show the session cost in the status bar even when it is `$0.0000` (for example when the model has no per-token pricing configured). Default: `false`, which hides the cost until it is above zero. |
| `compact_enabled`         | boolean | Master switch for all automatic conversation compaction (both between-turn and mid-turn). Default: `true`. When `false`, nothing is ever compacted automatically.            |
| `mid_turn_compact_threshold` | number | Mid-turn compaction threshold as a fraction of the context window. Defaults to `0.80`. Honored only when `compact_enabled` is `true`. See Mid-turn compaction below. |
| `always_show_welcome`     | boolean | Always show the welcome banner on startup, bypassing the one-shot marker file. Default: `false`.                                                                               |
| `auto-update-themes`      | boolean | When `true`, always regenerate themes on version change without asking. When `false`, never regenerate. When unset, asks interactively.                                         |
| `edit_system`             | string  | Edit system: `"hashedit"` (default and only mode). Legacy `"similarity"` settings select hashedit.                     |
| `custom_providers`        | object  | Map of provider aliases to `{ "provider_type", "base_url", "api_key_env", "api_style", "headers", "danger_accept_invalid_certs", "timeout_secs" }`. `provider_type` must resolve to a built-in provider type; `api_key_env` is optional. For OpenAI providers, `api_style` selects `"responses"` or `"completions"`, `headers` sets custom HTTP headers (values support `${ENV_VAR}` expansion), and `timeout_secs` overrides the HTTP timeout. `danger_accept_invalid_certs` disables TLS verification. See the OpenAI API styles section below. |
| `permission`              | object  | Permission rules using glob patterns; see the permission config notes below.                                |
| `permission-regex`        | object  | Same structure as `permission` but patterns are interpreted as regex instead of glob.                       |
| `permission-allow`        | object  | Map of tool names to lists of glob patterns to allow. Works alongside the `permission` field. See below.    |
| `permission-ask`          | object  | Map of tool names to lists of glob patterns to prompt on. Works alongside the `permission` field. See below.|
| `permission-deny`         | object  | Map of tool names to lists of glob patterns to deny. Works alongside the `permission` field. See below.     |
| `restrictive`             | boolean | Select restrictive permission mode (ask for every operation). Overridden by `accept_all`/`yolo` if those are also true.                                                     |
| `accept_all`              | boolean | Select standard permission mode with auto-allow within CWD (equivalent to `default_permission_mode = "standard"`). Overridden by `yolo` if true.                            |
| `yolo`                    | boolean | Select yolo mode (allow all, ask for destructive bash commands).                                                                                                            |
| `permission-modes`        | array   | List of mode names that apply config-based rules. Default: `["guarded", "standard", "yolo"]`. Modes excluded from this list skip config rule matching entirely.             |
| `sandbox`                 | boolean | Run bash commands in the bubblewrap sandbox. Default: `false`.                                                                                                              |
| `default_permission_mode` | string  | Permission mode when no mode boolean/CLI flag is set. Accepts: `standard` (default), `restrictive`, `readonly`, `guarded`, `yolo`.                                          |
| `show_tool_details`       | boolean or integer | Show tool-result previews in the TUI. `false` hides output, `true` shows all lines, an integer limits to that many lines (e.g. `3`). Default: `3`. |
| `show_reasoning`          | boolean | Show streamed reasoning text in the TUI. Can still be toggled at runtime with `Ctrl+R` or `/reasoning`. Default: `false`. |
| `statusline`              | table   | Configurable status bar (up to 3 lines of colored segments). When absent, a built-in default layout is used. See Status bar below. |
| `chat_left_margin`        | integer | Left padding (columns) for the chat area only; input and status rows are unaffected. Default: `0`. |
| `editor`                  | string  | Editor command for `Ctrl+G` (default: `$EDITOR` env var, then `editor`, then `nano`).                                                                                        |
| `api_keys`                | object  | Map of provider names to API keys (e.g. `"openai": "sk-..."`). Used as fallback when the corresponding env var is not set.                                                   |
| `quick_models`            | object  | Map of quick-model names to `{ "provider", "model", "reserve_tokens"?, "input_token_cost"?, "output_token_cost"?, "temperature"?, "extra_body"? }`. Can be switched with `/models <name>` or `--quick-model=<name>`. See Provider-specific request body parameters below for `extra_body`. |
| `subagent_models`         | array of strings | Permitted model IDs or quick-model aliases exposed as `task.model` options. The first is the default. Unknown selections are rejected. |
| `subagent_provider`       | string | Provider used for raw IDs in `subagent_models`; quick-model aliases use their own provider. |
| `mcp_servers`             | object  | MCP server map when compiled with the `mcp` feature. When omitted, recommended MCPs are auto-configured (see below).                                                   |
| `enable-exa-mcp`          | boolean | Auto-configure the Exa Web Search MCP server. Default: `true`.                                                                                                         |
| `enable-context7-mcp`     | boolean | Auto-configure the Context7 MCP server. Default: `false`.                                                                                                              |
| `enable-grepapp-mcp`      | boolean | Auto-configure the Grep.app MCP server. Default: `false`.                                                                                                              |
| `allow_all_mcp_calls`     | boolean | When `true`, permission checks are skipped for all MCP tool calls. Default: `false`.                                                                                   |
| `acp_servers`             | object  | ACP server config map when compiled with the `acp` feature. See the ACP section below.                                                                                       |
| `acp_host`                | string  | TCP bind host for ACP server mode (equivalent to `--acp-host`).                                                                                                              |
| `acp_port`                | integer | TCP bind port for ACP server mode (equivalent to `--acp-port`, default: 7243).                                                                                               |
| `colors`                  | object  | Background color overrides for the TUI. See the colors section below.                                                                                                       |

RTK bash wrapping is controlled by the `rtk` Cargo feature, not by runtime
configuration. Builds compiled with `--features rtk` execute every bash tool
command as `rtk bash -lc <command>` while still checking permissions against the
original command. Builds without the feature keep the historical bash execution
path. When compiled with `rtk`, the bash tool exposes a per-call `disable_rtk`
boolean so the agent can bypass RTK for commands that need raw output.

## Mid-turn compaction

Auto-compaction protects long tool-call sequences in both the TUI and Emacs.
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
  including context-limit recovery. `--no-session` also disables it. The TUI
  `/loop` mode uses its own loop controls and does not use these checks.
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
the isolated `/btw` agent so they behave identically.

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

Use `/fast on`, `/fast off`, or `/fast status` in the TUI or Emacs. `/fast` without
an argument toggles the setting. Changes require an idle session. Fast mode
controls require the `openai-codex` or `codex` subscription provider. The saved
preference survives model/provider switches but does not affect other providers.
Model and account eligibility are enforced by the backend; an unsupported request
can fail rather than silently changing to another model or reasoning effort.

The default TUI status bar and Emacs prompt show `fast (requested)` when enabled.
Custom TUI layouts can add `{ item = "fast" }`. Emacs also offers
`M-x zerostack-fast-mode` and `C-c /` → `fast` (Hydra key `f`). These indicators
report the requested mode, not a tier confirmed by the backend. Cost estimates do
not apply a Fast mode billing multiplier.

An explicit setting overrides `extra_body.service_tier`: `fast` sends
`"priority"`, and `standard` removes that field. When no typed setting is present,
existing `extra_body` behavior remains unchanged. There is no per-quick-model
typed tier setting.

Fast mode applies to main-agent turns, including print and loop turns.
This typed setting does not affect compaction, explore agents, or `/btw`.
Process-isolated task subagents explicitly use standard processing, even when the parent or global
config selects Fast mode. This avoids an implicit increase in their credit use.

## Status bar

The status bar at the bottom is configurable through `[statusline]`: up to 3
lines, each an ordered list of segments. When `[statusline]` is absent, a
built-in single-line layout is used.

```toml
# Line 1
[[statusline.lines]]
segments = [
  { item = "cwd", color = "blue" },
  { item = "separator", text = " " },
  { item = "git_branch", color = "magenta" },
  { item = "git_changes", color = "yellow" },
  { item = "flex_separator" },          # fills the row, pushing the rest right
  { item = "context_used", color = "green" },
  { item = "separator", text = "/" },
  { item = "context_max", color = "green" },
  { item = "separator", text = " " },
  { item = "context_percentage", color = "green" },
]

# Line 2 (optional)
[[statusline.lines]]
segments = [
  { item = "session_name" },
  { item = "separator", text = "  " },
  { item = "session_id", color = "dark_grey" },
  { item = "flex_separator" },
  { item = "tokens_input", color = "cyan" },
  { item = "separator", text = " " },
  { item = "tokens_output", color = "cyan" },
  { item = "separator", text = " " },
  { item = "tokens_reasoning", color = "dark_magenta" },
  { item = "separator", text = " " },
  { item = "cost", color = "green" },
]

# Line 3 (optional)
[[statusline.lines]]
segments = [{ item = "prompt", color = "white", bg = "#202020" }]
```

Each segment has:

| Field   | Description |
| ------- | ----------- |
| `item`  | The element to show (required). See the list below. |
| `color` | Foreground color: a name (`red`, `dark_cyan`, `light_blue`, ...) or `#rrggbb`. Optional. |
| `bg`    | Background color, same format. Optional. |
| `text`  | Literal text for the `separator` item. Optional (defaults to a space). |
| `left`  | Powerline cap glyph drawn before the item. A name (see below) or any literal string. Optional. |
| `right` | Powerline cap glyph drawn after the item. Optional. |
| `icon`  | Glyph shown before the value. `true` uses the item's built-in icon; a string sets a custom one (a named icon or a literal glyph). Optional. Needs a Nerd Font. |
| `always` | Force a numeric item (`tokens_input`, `tokens_output`, `tokens_reasoning`, `cost`) to show even when its value is `0` (normally hidden until non-zero). Optional. |

Items with a built-in icon (used by `icon = true`): `git_branch`, `git_changes`,
`git_status`, `cwd`, `model`, `cost`, `context_used`/`context_max`/
`context_percentage`, `session_name`/`session_id`, `prompt`, `mode`, `loop`,
`btw`, `compaction`. Named custom icons for `icon = "<name>"`: `branch`,
`folder`, `chip`, `dollar`, `database`, `hash`, `terminal`, `lock`, `pencil`,
`sync`. Any other value is used literally, so a raw codepoint works too.

```toml
[[statusline.lines]]
segments = [
  { item = "git_branch", color = "magenta", icon = true },
  { item = "cwd", color = "light_blue", icon = "folder" },
]
```

`left`/`right` caps are drawn in the segment's `bg` color (falling back to its
`color`) over the status-bar background, so they read as the segment's edge.
They render only when the item is shown, and need a Nerd Font / Powerline font.
Named caps: `pl_right` (), `pl_left` (), `pl_right_thin` (),
`pl_left_thin` (), `pl_round_right` (), `pl_round_left` (),
`pl_flame_right`, `pl_flame_left`. Any other value is used as-is, so a raw
codepoint like `""` also works. Example:

```toml
[[statusline.lines]]
segments = [
  { item = "model", color = "white", bg = "#3b4252", left = "pl_round_left", right = "pl_round_right" },
]
```

Available items:

| Item                  | Shows |
| --------------------- | ----- |
| `session_name`        | The session name (hidden when empty). |
| `session_id`          | The first 8 characters of the session id. |
| `cwd`                 | The working directory name (folder only). |
| `cwd_full`            | The full working directory path, with `$HOME` shortened to `~`. |
| `worktree`            | Linked git worktree name (hidden when not in a linked worktree). |
| `git_branch`          | Current git branch (or short commit on detached HEAD). |
| `git_changes`         | Working-tree changes: `+staged ~modified -deleted ?untracked` (non-zero parts only; hidden when clean). |
| `git_status`          | Upstream sync and dirty marker: `↑ahead ↓behind *`, or `✓` when clean and in sync. |
| `model`               | The active model id. |
| `model_short`         | The model id without its provider prefix (e.g. `deepseek-v4-pro`). |
| `provider`            | The active provider name. |
| `tokens_input`        | Total input tokens this session. |
| `tokens_output`       | Total output tokens this session. |
| `tokens_reasoning`    | Total provider-reported reasoning tokens this session (`thinking:<n>`). |
| `context_used`        | Current context size in tokens. |
| `context_max`         | The model's context window. |
| `context_percentage`  | Context used as a percentage of the max. |
| `cost`                | Session cost (hidden at `$0.0000` unless `show_cost_always` is set). |
| `mode`                | Security mode when not `standard` (`mode:<name>`). |
| `loop`                | Active loop label. |
| `compaction`          | Number of compactions (`cmp:<n>`). |
| `btw`                 | `/btw` side-question token/cost usage. |
| `reasoning`           | Shows `reasoning` when reasoning is enabled (hidden when off). |
| `fast` | Shows `fast (requested)` when the session selects Codex Fast mode. Hidden for standard mode and other providers. |
| `message_count`       | Number of messages in the session. |
| `session_age`         | Time since the session was created (e.g. `5m`, `2h10m`). |
| `session_updated`     | Time since the last message (same format). |
| `clock`               | Current local time (`HH:MM`). |
| `host`                | Machine hostname. |
| `user`                | Current username. |
| `separator`           | Literal text from `text` (default a space). Trimmed around hidden items. |
| `flex_separator`      | Expands to fill the remaining width; several split the space evenly. |

The `git_changes` and `git_status` items run `git status` once a second (only
when one of them is used). All other items are read from the session.

## Colors

The `colors` object accepts three optional string fields, each of which can be a
named color or hex color (e.g. `"#1e1e2e"`). Named colors are case-insensitive.
Accepted values:

- `chat_background` — background color for the main conversation buffer.
- `input_background` — background color for the text input area.
- `status_background` — background color for the status bar (lowest line).

Supported named colors: `reset`, `black`, `red`, `green`, `yellow`, `blue`,
`magenta`, `cyan`, `white`, `grey`, `dark_grey`, `dark_red`, `dark_green`,
`dark_yellow`, `dark_blue`, `dark_magenta`, `dark_cyan`.

Example:
```json
{
  "colors": {
    "chat_background": "#1e1e2e",
    "input_background": "#181825",
    "status_background": "#11111b"
  }
}
```

Permission actions are lowercase strings: `allow`, `ask`, or `deny`. Each tool
rule can be a single action or an object mapping patterns to actions. Supported
permission tool keys are `bash`, `read`, `write`, `edit`, `grep`, `find_files`,
`list_dir`, `todo_write`, and `code_search`. MCP-backed tools are checked under
`mcp_tool:{server_name}:{tool_name}`. Use `"*"` for the default action,
`external_directory` for absolute-path rules outside the working directory, and
`doom_loop` for repeated identical tool calls (default: `ask`). If `bash` is
omitted, zerostack installs its built-in safe bash allow/deny rules.
Calls that permission rules allow stay allowed when repeated. They do not produce
loop coaching messages. The `doom_loop` action applies only to calls that would
otherwise require approval.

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

The first time you connect, run `/mcp login <server>` inside the TUI. zerostack
prints an authorization URL and copies it to your clipboard; open it in a
browser, approve access, and the redirect is caught on the loopback port. The
browser wait runs in the background, so the TUI stays responsive (you can keep
working or select the URL with the mouse to copy it). The token is saved to
`<data_dir>/mcp-oauth/<server>.json` (mode 0600 on unix), and the server
reconnects automatically once authorization completes. Later sessions reuse the
stored refresh token and reconnect without a browser. Use
`/mcp logout <server>` to remove a stored token. A server with OAuth enabled but
no stored token fails to connect until you log in. OAuth callbacks preserve the
RFC 9207 `iss` parameter for issuer validation, including servers such as Linear
that require it.

The authorization server may live on a private address (a LAN name or a
Tailscale `100.64.0.0/10` address). zerostack allows private addresses for the
metadata lookups, because the server URL comes from your own config. Link-local
and other reserved ranges stay rejected.

### Recommended MCP servers

When `mcp_servers` is not explicitly set, three recommended MCP servers are
available. Each can be toggled with a boolean config key (all default to the
listed API key environment variable when that variable is set):

| Key                    | Default | Description                                     | Env var              |
| ---------------------- | ------- | ----------------------------------------------- | -------------------- |
| `enable-exa-mcp`       | `true`  | Exa web search (mcp.exa.ai)                     | `EXA_API_KEY`        |
| `enable-context7-mcp`  | `false` | Context7 documentation lookup (mcp.context7.com) | `CONTEXT7_API_KEY`   |
| `enable-grepapp-mcp`   | `false` | Grep.app semantic code search (mcp.grep.app)     | `GREP_APP_API_KEY`   |

Set `enable-exa-mcp = false` to disable the Exa default without touching
`mcp_servers`. Set `"mcp_servers": {}` to disable all MCP auto-configuration.

## Status signals

Pass `--status-socket <path>` to report run state to an external supervisor over
that Unix domain socket. The message set, ordering guarantees, and listener
rules are in [STATUS_SIGNALS.md](STATUS_SIGNALS.md). There is no config-file key
for this: the socket path is per process, and the flag is the only way to set
it.

## ACP (Agent Communication Protocol) configuration

When compiled with the `acp` feature, zerostack can act as an ACP agent server.
The following config keys are available:

| Key           | Type    | Description                                            |
| ------------- | ------- | ------------------------------------------------------ |
| `acp_servers` | object  | Named ACP server configurations (see below)            |
| `acp_host`    | string  | TCP bind host for ACP server (default: stdio mode)     |
| `acp_port`    | integer | TCP bind port for ACP server (default: 7243)           |

ACP server configs (in `acp_servers`) support two transport types:

```json
{
  "acp_servers": {
    "tcp-server": {
      "host": "127.0.0.1",
      "port": 7243,
      "api_key": "optional-key"
    }
  }
}
```

When `--acp` is passed without `--acp-host`, zerostack runs in stdio mode
(the editor spawns it as a subprocess). With `--acp-host`, it listens on TCP.

## TOML configuration

zerostack prefers `config.toml` over `config.json` when both exist. If neither
file exists, a default `config.toml` is created automatically.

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

Hashedit is the default and only edit system. The read tool returns a file CRC
header and lines with `N|TAG` references. Legacy configuration and CLI values of
`similarity` select hashedit. SEARCH/REPLACE editing is removed.

```toml
edit_system = "hashedit"
```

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

Repeated reads remain permitted. `deny_repeated_reads` is a compatibility setting
that now controls an unchanged-window warning, not a denial. Failed reads do not
enter the tracker. External file changes produce a new revision.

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

`--edit-system hashedit`, `/editsys`, and `/editsys hashedit` remain available.

## Advisor

The advisor tool lets the agent consult a stronger reviewer model (or the
user, in human-handoff mode) for strategic guidance before making important
decisions. This follows the [advisor strategy](https://claude.com/blog/the-advisor-strategy):
a cheaper "executor" model drives the task and escalates to a more capable
model only when needed.

### TOML

```toml
[advisor]
enabled = true
model = "deepseek/deepseek-v4-pro"
# provider = "openrouter"         # defaults to main provider
# max_uses = 3                    # max advisor calls per request (nil = unlimited)
# human_handoff = false           # route advisor calls to the user instead
# advisor_kilobytes_limit = 256   # max KB of conversation context (split half head / half tail)
```

### JSON

```json
{
  "advisor": {
    "enabled": true,
    "model": "deepseek/deepseek-v4-pro",
    "max_uses": 3,
    "human_handoff": false,
    "advisor_kilobytes_limit": 256
  }
}
```

### CLI flags

| Flag | Description |
|------|-------------|
| `--advisor` | Enable the advisor tool |
| `--advisor-model <name>` | Advisor model name |
| `--advisor-provider <name>` | Provider for the advisor model |
| `--advisor-max-uses <n>` | Max advisor calls per request |
| `--advisor-human-handoff` | Route advisor calls to the user |
| `--advisor-kilobytes-limit <n>` | Max KB of conversation context sent to advisor (default: 256) |

### Human handoff mode

When `human_handoff = true`, the agent's advisor calls are redirected to the
user instead of a second model. The agent pauses, shows its question, and the
user types a response. This is useful for:

- Reviewing the agent's approach before it writes code
- Stepping in when the agent is stuck or uncertain
- Teaching the agent your preferences interactively

### Runtime control

The `/advisor` slash command provides runtime control:

```
/advisor                    Show current advisor status
/advisor on|off             Enable or disable the advisor
/advisor handoff [on|off]   Toggle human handoff mode
/advisor model <name>       Change the advisor model
/advisor max-uses <n>       Set max advisor calls per request (0 = unlimited)
/advisor context-limit <n>  Set max kilobytes of conversation context
```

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
