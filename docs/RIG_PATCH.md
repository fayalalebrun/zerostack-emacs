# Vendored rig-core

`vendor/rig-core` is rig-core 0.47.2 with two patches. `Cargo.toml` selects it:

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
   emits `{"type": "input_audio", "audio_url": "data:<mime>;base64,<bytes>"}`
   instead of failing. The Responses API takes audio as a URL field, like
   `input_image`, not the chat-completions shape: sending `input_audio` with
   `data` and `format` is rejected with `Missing required parameter:
   ...audio_url`.

Nothing in `rig-agent`, `rig-http`, or `rig-reqwest` needs to change: the encoder
lives in rig-core.

## Re-applying after a rig upgrade

```sh
# 1. Take the new crate into vendor/
cargo vendor rig-core            # or copy from ~/.cargo/registry/src/.../rig-core-<ver>
# 2. Apply the patch, fixing the hunks if they moved
patch -p1 -d vendor/rig-core < patches/rig-core-audio.patch
patch -p1 -d vendor/rig-core < patches/rig-core-catalog.patch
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

Verified directly against the API (2026-12-13), with the same credentials the
codex route uses:

    POST https://chatgpt.com/backend-api/codex/responses
    {"model":"gpt-6.3-astra","store":false,"stream":true,"input":[
      {"type":"message","role":"user","content":[
        {"type":"input_text","text":"How many seconds of audio is attached, and is it a
         pure tone or speech?"},
        {"type":"input_audio","audio_url":"data:audio/wav;base64,…"}]}]}

    → "The audio is 3 seconds long and contains a pure tone."

The file was a synthetic 3 s 660 Hz WAV, so both the duration and the content
came from the audio. A 0 s WAV returns `audio_too_short`, which is a further
confirmation that the part is decoded rather than ignored.

Not verified: the round trip from a zerostack tool result. Delivery happens on
the turn after the read, because a tool result cannot carry audio (rig has no
such content variant) and rig 0.47's hook API cannot inject a message after a tool
call. A print-mode run (`-p ...`) is not a valid test: tool results are not
persisted to the session there, so nothing is attached to replay.

A correct live check is therefore two turns in an interactive session: read the
recording, then ask about it in the following message.

## Cost

`vendor/rig-core` is 8.4 MB of source. The patch is two hunks, so an upgrade is a
rebase of 42 lines against a file that moves slowly (47 lines today). If upstream ever adds audio
to the Responses encoder, delete `vendor/` and the `[patch.crates-io]` section.

## Same-turn audio

A recording read by a tool reaches the model in the **same turn**, which is what
makes it usable: the answer arrives in the reply to the prompt that asked for the
file, not one prompt later.

It works in three steps:

1. `read` returns the description as text plus a marker part:
   `{"zerostack_audio": {"description": …, "url": "data:audio/wav;base64,…"}}`.
   It still registers the session attachment, which stays the replay and
   compaction record.
2. `result_output` in the vendored encoder recognises the marker, keeps the
   description as the function output's text, and collects the URL. The marker is
   never sent to the API.
3. Right after the `function_call_output` item, the encoder pushes a user message
   carrying `{"type": "input_audio", "audio_url": url}`. A function output cannot
   carry content parts, but a user message can, and the API accepts audio there.

`rig-agent` needs no patch: the marker travels in `ToolResultContent::Json`, which
already exists, so the loop and the crates.io crates are untouched.

Verified, single turn, print mode, codex route:

```
file:    /tmp/qz-1.wav — 0.7 s at 300 Hz, then 0.7 s at 1200 Hz
prompt:  use the read tool on /tmp/qz-1.wav, then answer: total duration, how
         many distinct tones, does the pitch rise or fall
answer:  1.4 seconds, 2 distinct tones, rising pitch.
```

The filename carries no hint, so all three facts came from the audio. Two earlier
attempts to prove this were invalid and are recorded here so the mistake is not
repeated: a 3 s file named `tone3s.wav` leaked its answer in the name, and a
print-mode run before the marker existed had no audio in the request at all.

Chat-completions routes still get audio only on the next turn: their tool
messages carry text, and their audio encoding happens on user messages.

## Interactive audio window

Before a new Emacs or terminal prompt, ZeroStack checks stored recordings and
pending uploads on OpenAI and Codex routes. The local limits are 20 minutes
of measured audio and 64 MiB of file data. WAV headers supply the duration.
For other formats, `get_context_remaining` reports an upper bound on the time
left. The provider can still reject the combined audio.

On an explicit combined `audio_too_large` rejection before response output,
ZeroStack removes enough older recordings to meet both limits. If the estimated
size already fits, it removes one older recording. It retries up to three times. It
keeps the current turn together. It saves the omission on that attachment,
not on the file. Other uses of the same recording remain independent. Emacs
shows the removal in the activity log. This does not change the file size
limit for a single `read` call.

## Model catalog memory

`patches/rig-core-catalog.patch` makes the default `ModelFacts::for_model`
lookup load only the requested model. Each vendor index borrows JSON rows from the
binary. Exact IDs and dated aliases reuse the same model spec.
Explicit catalogs and bound specs still take priority. `Catalog::builtin()`
still returns the full catalog. Run `cargo test models_catalog_tests` to compare
every built-in model with the full catalog after a Rig update.
