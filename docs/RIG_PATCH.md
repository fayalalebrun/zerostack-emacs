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

The audio patch changes two files:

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

## Tool audio and replay

For OpenAI Responses and Codex, `read` advertises native audio if the model
catalog does not refuse it. A read checks the model again before it returns
bytes. Other tool transports refuse audio instead of sending base64 as text.
The route also checks the container, not only the modality: the API reads the
MIME out of the data URL and rejects the whole request for one it does not list
(`Invalid audio URL. Expected a raw base64 data URL with a supported audio MIME
type.`). `provider::RESPONSES_AUDIO_MIMES` holds the accepted containers
(wav, mpeg, mp4, ogg, webm, pcm) and `media_refusal` refuses a FLAC or AAC
recording in `read`, in an upload, and on replay, where a stored one becomes a
note instead of a request that fails every turn. The audio window ignores a
recording the wire refuses.
This does not change the separate user upload path.

Rig has no audio variant in `ToolResultContent`. The live tool and history
replay use `audio_part` to make the same internal JSON part. The Responses
encoder replaces that part on `read` results with
`{"type":"input_audio","audio_url":"data:audio/wav;base64,…"}` in the
`function_call_output.output` array. The description appears once. No extra
user message is necessary. A tool event carries the exact bytes to the session.
It does not look up the original file by path. If the current model cannot
receive the stored recording, the note applies only to the current request.

The `audio_tool_output_survives_followup_and_reload_on_the_responses_wire`
test captures local HTTP requests for two concurrent reads, a follow-up,
and a session reload. It checks the payload against the original WAV bytes
after the source file is gone. This tests serialization, not model perception.
Use a neutral filename and ask about different features of a synthetic signal
on each turn for a live listening check.

## Interactive audio window

Before an Emacs prompt or a resumed child prompt, ZeroStack checks stored recordings and
pending uploads on OpenAI and Codex routes. The local limits are 20 minutes
of measured audio and 64 MiB of file data. WAV headers supply the duration.
For other formats, `get_context_remaining` reports an upper bound on the time
left. The provider can still reject the combined audio.

On an explicit combined `audio_too_large` rejection before response output,
ZeroStack removes enough older recordings to meet both limits, oldest first,
and sends the request again. If the estimate already fits, it removes one older
recording before trying. It retries as long as a recording is left to remove.
The newest recording — the upload or the tool output that request just carried
— always stays, so one recording larger than the window is answered by the
provider rather than dropped. A turn that reads more recordings than the
window holds therefore loses its own oldest ones instead of failing. The omission is
saved on that attachment, not on the file. Other uses of the same recording remain
independent. Emacs shows the removal in the activity log. This does not change
the file size limit for a single `read` call.

The model is told what went and what it can do about it. A dropped `read` result
keeps its path and gains `[file: audio dropped to fit the audio window; read the
file again if you need to hear it]`; a dropped upload says to ask for the
recording again. The note is rebuilt on every replay, so it survives reloads,
and the newest recording never becomes a note. An audio `read` also reports
what is left of the window after that recording, and the usage snapshot is
refreshed whenever media enters the transcript, so `get_context_remaining`
describes the budget of the next request rather than of the last trim.

Persistent Emacs sessions check the account cache at each prompt and refresh
expired records. Debug logs show the preflight byte count, duration, and
number of evictions. The Codex transport logs the number of encoded audio
parts. These diagnostics do not contain audio bytes.

## Model catalog memory

`patches/rig-core-catalog.patch` makes the default `ModelFacts::for_model`
lookup load only the requested model. Each vendor index borrows JSON rows from the
binary. Exact IDs and dated aliases reuse the same model spec.
Explicit catalogs and bound specs still take priority. `Catalog::builtin()`
still returns the full catalog. Run `cargo test models_catalog_tests` to compare
every built-in model with the full catalog after a Rig update.
