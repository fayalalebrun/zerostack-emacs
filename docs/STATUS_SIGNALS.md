---
description: "Wire protocol for the status-signal Unix domain socket: every message, its ordering guarantees, the run-boundary invariant, listener rules, and which modes emit what."
---

# Status signals

This is the single source of truth for the status-signal protocol. `docs/CONFIG.md`
and `README.md` link here instead of restating the message list. If you edit the
protocol, edit this file.

## Overview

zerostack can report its run state to an external supervisor (a status bar, a
parallel-agent manager, or any other tooling) over a Unix domain socket. The
direction is one-way: zerostack sends, the listener observes. Delivery is best
effort: zerostack connects, writes, and drops the connection for every message.
It never blocks its own run waiting for the listener, and it never retries or
queues a message the listener missed.

## Enabling

The `status-signals` feature is in the default build, so no extra build flags
are needed. Pass `--status-socket <path>` to turn emission on. With the flag
omitted, zerostack sends nothing.

The listener must bind and `accept()` the Unix domain socket at `<path>` before
zerostack starts sending. Each message is a fresh connection. If nothing is
listening when zerostack connects, the write is silently dropped and the run
continues as if `--status-socket` were absent.

## Message table

Every message is one ASCII line terminated by a single `\n`, delivered as its
own connect-write-close.

| Message | Since | Meaning |
| --- | --- | --- |
| `start` | v1.0 | A turn has begun. |
| `stop` | v1.0 | A turn has ended. |
| `git-conflict` | v1.0 | A worktree merge hit a conflict and is prompting the user. Emitted at two worktree-merge prompts; there is no matching "left this wait" signal. |
| `blocked:permission` | v1.1 | The interactive permission prompt is on screen and zerostack waits for a human decision. |
| `state:working` | v1.1 | A wait reported by a `blocked:<reason>` message has ended and zerostack works again. |

`blocked:<reason>` and `state:<state>` are lowercase ASCII tokens with no
whitespace and no `\n`. This protocol version defines exactly one reason,
`permission`, and exactly one state, `working`. More reasons and states (for
example an `idle` state) are reserved for later protocol versions and are not
emitted today.

## Ordering guarantees

A permission wait is bracketed in this exact order:

```
start -> blocked:permission -> state:working -> ... -> stop
```

`blocked:permission` is sent only after the prompt is visible on screen, and
`state:working` is sent only after the user's decision is taken, before that
decision goes back to the waiting tool. This holds for every decision the
prompt accepts: allow once, allow always, deny, and Esc. If the prompt path
fails with an error after reporting `blocked:permission`, the listener still
receives `state:working` before the prompt path returns, so the pair is always
balanced.

`state:<state>` reports the state zerostack is in after a wait ends. It is not
an event with pairing or nesting semantics. Waits are serialized today (one
prompt at a time), so a consumer must not build a stack on `blocked:` /
`state:` pairs. `git-conflict` stays a v1.0 attention event without a release
signal in this version.

## Run-boundary invariant

A `blocked:<reason>` or `state:<state>` message never adds an extra `start` or
`stop`, and never removes one. Across a whole turn, the subsequence made of
only `start`, `stop`, and `git-conflict` messages is byte-for-byte identical,
in the same relative order, to what protocol v1.0 emitted for that turn. Filter
out every line that is not `start`, `stop`, or `git-conflict`, and what remains
is exactly the v1.0 stream.

## Listener rules

- Split incoming bytes on `\n`; a message is everything up to and including
  each `\n`.
- Ignore any line you do not recognise. This is how the protocol stays
  backward compatible: a v1.0 listener that ignores `blocked:*` and `state:*`
  sees no behavior change when talking to a v1.1 sender.
- Every message is its own connection carrying exactly one line, so a read on
  an accepted stream yields at most one line. Batching is not part of v1.1.
- Unlink a stale socket file before bind. A crashed listener leaves the inode
  behind, and every later signal is then silently dropped with `ECONNREFUSED`.
- The sender connects per message and blocks synchronously on `connect` and
  `write_all`, ignoring the result. Accept and read promptly: a listener that
  stalls in its accept loop stalls zerostack's own run, because the sender
  waits on that same connect/write to complete.
- If you track a single "current state" for display, let the last recognised
  `state:<state>` win. A `state:working` that arrives after a `stop` (possible
  on some error paths) is harmless: `stop` still arrives and wins as the run
  boundary, and showing `working` for slightly longer than the run lasted is
  preferable to showing nothing.

## Trust model

zerostack connects to whatever path `--status-socket` names. It never creates
the path and never checks the peer. Anything that can bind that path first
observes the agent's activity timeline, and, because the sender blocks on
`connect` and `write` with no timeout, can stall the agent. Put the socket in
`$XDG_RUNTIME_DIR` or a 0700 directory, never a shared `/tmp`. Messages carry
no session content, no tool names, no commands, and no prompt text, and future
reasons must keep that property.

## Per-mode matrix

| Mode | Emits v1.0 messages (`start`/`stop`/`git-conflict`) | Emits `blocked:permission` / `state:working` |
| --- | --- | --- |
| Interactive terminal UI | Yes | Yes |
| Headless `-p` | Yes | No |
| Headless `--loop` | Yes | No |
| Emacs session daemon | No | No |

Non-interactive modes (`-p` and `--loop`) pass no ask channel to the permission
checker, so an Ask verdict is denied before any prompt is drawn. There is no
permission wait to report, so these modes never emit `blocked:permission` or the
paired `state:working`. A consumer that runs zerostack headlessly should not
wait for either line.

Emacs session daemons report permission waits over the Emacs protocol instead:
the board marks the session as waiting for permission and the attention list
names the request. The status socket stays a terminal-UI feature because the
Emacs launcher owns its own event channel.

## Version history

| Protocol version | Messages added |
| --- | --- |
| v1.0 | `start`, `stop`, `git-conflict` |
| v1.1 | `blocked:permission`, `state:working` |
