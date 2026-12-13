# Vendored rig-core

`vendor/rig-core` is rig-core 0.47.2 with one patch. `Cargo.toml` selects it:

```toml
[patch.crates-io]
rig-core = { path = "vendor/rig-core" }
```

## Why

The Responses API — the wire the `openai-codex` provider uses — accepts inline
audio, but upstream rig has no audio part for it. The encoder rejects the
content (`unsendable("audio")`), and the history shaper that runs first replaces
the part with a literal placeholder:

```
(audio omitted: the provider cannot receive it in this form)
```

Nothing fails, so a turn completes and the model reports an attachment it cannot
hear. `gpt-6.3-astra` accepts audio; on the unpatched tree it received silence.

Verified in the newest published rig (`0.48.0-rc.1`): the same rejection is still
there, and its audio work is a separate live/realtime client, not request content.

## The patch

Two hunks in `patches/rig-core-audio.patch`, 42 lines total:

1. `src/providers/openai/responses_api/wire.rs` — `encodes()` claims inline
   base64 audio. Without this the shaper substitutes the placeholder before the
   encoder runs.
2. `src/providers/openai/responses_api/mod.rs` — the `UserContent::Audio` arm
   emits `{"type": "input_audio", "input_audio": {"data": …, "format": …}}`
   instead of failing. The shape mirrors `wire/chat.rs`, which the same API
   family already uses for chat completions.

Nothing in `rig-agent`, `rig-http`, or `rig-reqwest` needs to change: the encoder
lives in rig-core.

## Re-applying after a rig upgrade

```sh
# 1. Take the new crate into vendor/
cargo vendor rig-core            # or copy from ~/.cargo/registry/src/.../rig-core-<ver>
# 2. Apply the patch, fixing the hunks if they moved
patch -p1 -d vendor/rig-core < patches/rig-core-audio.patch
# 3. Confirm the two markers survived
grep -n input_audio vendor/rig-core/src/providers/openai/responses_api/mod.rs
grep -n 'Media::Audio' vendor/rig-core/src/providers/openai/responses_api/wire.rs
```

Then regenerate the patch so it matches what is on disk:

```sh
for f in src/providers/openai/responses_api/mod.rs src/providers/openai/responses_api/wire.rs; do
  diff -u "$HOME/.cargo/registry/src/index.crates.io-*/rig-core-<ver>/$f" \
          "vendor/rig-core/$f" --label "a/$f" --label "b/$f"
done > patches/rig-core-audio.patch
```

## How it is guarded

- `provider_carries_audio("openai-codex")` is true because of this patch. The
  multimodal tests assert the codex route accepts audio the model accepts, and
  that a route without an audio part (`anthropic`) still refuses it — so
  reverting the vendor directory to pristine source fails those tests.
- The encoder change is exercised only when a request actually carries audio, so
  a green test suite is not proof that a recording was heard.

## What is verified, and what is not

Verified:

- `read` on a WAV produces a session attachment (`kind: audio`, duration parsed,
  token cost charged) — visible in the session JSON.
- The gate refuses audio on routes whose wire cannot encode it and accepts it on
  `openai-codex` after this patch.
- The patch compiles and the crate builds against it; chat-completions audio
  serialisation is unchanged.

Not verified:

- That the model *perceives* the recording. Delivery happens on the turn after
  the read, because a tool result cannot carry audio (rig has no such content
  variant) and rig 0.47's hook API cannot inject a message after a tool call.
  So the recording rides history replay at the start of the next turn, and only
  then can a model answer questions about it.
- A print-mode run (`-p ...`) is not a valid test of this: tool results are not
  persisted to the session there, so nothing is attached to replay.

A correct live check is therefore two turns in an interactive session: read the
recording, then ask about it in the following message.

## Cost

`vendor/rig-core` is 8.4 MB of source. The patch is two hunks, so an upgrade is a
rebase of 42 lines against a file that moves slowly. If upstream ever adds audio
to the Responses encoder, delete `vendor/` and the `[patch.crates-io]` section.
