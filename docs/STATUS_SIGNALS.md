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
| `blocked:permission` | v1.1 | The daemon has a pending permission request. |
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

The daemon sends `blocked:permission` for the first pending permission request.
It sends `state:working` when the last permission wait ends or the turn stops.
A client does not have to be attached. A permission wait does not start a new
turn. Each queued follow-up starts its own turn, with its own `start` and `stop`.

Worktree merges now run in Emacs. They do not emit the old `git-conflict` signal.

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

| Mode | `start` / `stop` | `blocked:permission` / `state:working` |
| --- | --- | --- |
| Terminal and graphical Emacs sessions | Yes | Yes |
| Headless `-p` | Yes | No |
| Headless `--loop` | Yes | No |

Headless commands do not wait for an interactive permission decision.
Emacs daemons also send pending requests and answers over the session protocol.

## Version history

| Protocol version | Messages added |
| --- | --- |
| v1.0 | `start`, `stop`, `git-conflict` |
| v1.1 | `blocked:permission`, `state:working` |
