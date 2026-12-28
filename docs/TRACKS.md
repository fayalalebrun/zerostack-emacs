# Personal agent and Tracks

A track is a responsibility that survives the conversation and its worktree.
Ask the assistant in a coding session or your personal chat. There's no creation
form or public creation command. The board and CLI manage existing tracks.

## Try a reminder

In a conversation about a review, say:

> Remind me in two hours to follow up with the reviewer. Include this PR's link.

The assistant supplies the link, reminder text and deadline. In a regular session
it asks to send a proposal to your personal agent. Review the draft in the normal
permission prompt. Once the assistant confirms creation, open `M-x zerostack-board`
or try these commands:

```sh
zerostack track list
zerostack track check ID
zerostack track history ID
zerostack track dismiss ID
```

Replace `ID` with a track UUID or an unambiguous prefix. `check` brings the
check forward to now. `dismiss` marks the finding read without deleting it.
Open the personal chat or run `zerostack agent start` once to start automatic
scheduling. The daemon keeps working after you close the chat. No timer unit
or separate tool list is needed.

In `M-x zerostack-board`:

- `a` opens the persistent personal chat (`M-x zerostack-agent`).
- `RET` on a track shows instructions, recent findings and links to sessions
  still on the board. Opening a session doesn't clear a track's unread marker.
- `t` checks, edits, snoozes, pauses, resumes, completes or dismisses the selected
  track. Completed tracks with unread findings stay visible. Use **Show completed**
  to see the rest. `g` refreshes, including results of asynchronous investigations.

`M-x zerostack-track-watch-mode` optionally checks for new unread findings once a
minute and announces their titles in the Emacs echo area. This may contact the
configured SSH host. It doesn't run checks, mark anything read, or push alerts
to a phone. Without a connected client, findings wait on the host.

## Schedule and inspect work

For monitoring, ask in personal chat. If you ask in a coding conversation,
review the imported instructions on the owner and **resume** the track first.
For example:

> Check this PR every two hours starting now. Summarize new reviews, flag any
> requests for changes, and tell me when it merges.

Use the board, ask the personal agent, or manage the resulting track directly:

```sh
zerostack track show ID
zerostack track update ID --session SESSION_UUID
zerostack track update ID --interval 1d --at 30m
zerostack track snooze ID 3d
zerostack track pause ID
zerostack track resume ID
zerostack track complete ID
```

- `--at` accepts `now`, a duration (`m`, `h`, `d`) or an RFC 3339 timestamp with
  an offset, e.g. `2027-01-08T09:00:00-05:00`. Each day means 24 hours, not a
  local calendar recurrence. Durations range from one minute to 3650 days.
- `--interval` defaults to `once`. With an interval and no `--at`, the first
  check is one interval away; otherwise an unscheduled one-off is due now.
  The next interval starts when the last check finishes. After downtime, a track
  gets one check, not one per missed interval. An interval edit doesn't move the
  existing deadline; supply `--at` to change it too.
- `pause` or `complete` stops scheduling. `resume` preserves the old deadline;
  overdue tracks are eligible on the next tick. `snooze` reactivates at a future
  time. `check` reactivates now, **including any repeat schedule**. An edit or
  pause invalidates a pending result, but cannot undo actions already taken.
- `notify` (default) posts the instructions or title directly to Tracks, without
  a model turn or MCP connection. `investigate` schedules a follow-up in
  the main personal conversation with its usual tools and permissions. Ask
  the personal agent to complete the track or use `complete` to stop recurring
  monitoring. For a separate deadline, ask for a second, one-off reminder.

`zerostack agent host` resolves the owner without contacting it. `agent start`
starts or resumes the personal daemon and returns JSON attachment metadata.
`agent status` and `agent stop` inspect or stop the idle daemon. Stopping it
stops automatic scheduling until the next start.
The personal chat works directly on the owner with `track_list`, `track_history`,
`track_create` and `track_update`. In standard mode, the last two ask by default.

## Choose one host

The default owner is `localhost`. To use an always-on server, set this in the
**client's global** `config.toml`:

```toml
[board]
remote-enabled = true
ssh-hosts = ["homeserver", "coding"]

[agent]
host = "homeserver"
```

Use a trusted [SSH host or alias](CONFIG.md#ssh-hosts-for-the-emacs-board). On the
**owner**, omit `agent.host` or use `localhost`. Configure its provider, MCP
credentials, and anything it needs to access there. Zerostack doesn't forward
credentials or synchronize tracks between machines. Changing the host selects
another store; it doesn't move data or disable the previous owner's clock.

Track commands and personal session controls run on the selected owner. If it
is unreachable, commands fail instead of writing locally. The board keeps a
previous snapshot marked stale when available. Other hosts cannot redirect
requests. `track run-due` is owner-only and refuses to forward.

## Handoffs from coding sessions

A regular interactive assistant has `track_propose`, not access to the owner's
track list or editing tools. It should include the relevant URLs, identifiers,
current state, schedule and what to report. Only this structured draft and its
IDs travel, not the chat transcript, attachments or worktree. Check the draft
for sensitive details before approving. The daemon supplies the session ID.

- **With Emacs attached:** the coding machine saves the approved proposal in
  `track-handoffs.json` under its data directory. Emacs passes it to the owner
  selected by the client's global config. If both hosts are remote, the client
  uses its own SSH connections to `coding` and `homeserver`. Neither server
  needs SSH access to the other. The owner saves the track before returning a
  receipt. Its source link opens the original session if it is on the board.
- **Without confirmation:** `pending` means saved on the source, not confirmed
  on the owner. The assistant waits up to 15 seconds for a live receipt. Don't
  resubmit the request. Emacs retries failed transfers after a minute
  while connected, and replays pending proposals on reattach. A delay like
  `2h` starts at proposal time. Retrying the same proposal after a lost receipt
  won't create a second track, move the deadline or undo subsequent edits.
- **Without the laptop:** the personal daemon collects its own local
  proposals. To also collect from `coding`, give the owner noninteractive SSH
  access to that account and add the following to the **owner's global**
  `config.toml`:

```toml
[board]
remote-enabled = true
ssh-hosts = ["coding"]

[agent]
collect-from = ["coding"]
```

This pull is optional. Only list machines you trust to schedule work, including
proposals for investigations. Use the same host entries
on both machines for working session links, and one owner for each source outbox.
Each tick requests up to 16 pending proposals per source, even if its session
daemon has stopped. An unreachable source doesn't block checks on other tracks.
`track_propose` asks by default,
even in `yolo`. Only grant it on the **source** if you want to skip that review
for future requests. See [Permissions](CONFIG.md#permissions).

## How scheduled turns work

While the personal daemon runs, it wakes at the next deadline. Local edits
signal it immediately; CLI and remote edits are picked up within 30 seconds.
A separate collection pass checks proposal sources every minute. `track run-due`
is still available as a manual pass, not a prerequisite.

A busy conversation finishes its queued work first. The daemon then submits
the oldest due investigation as a labelled prompt with the instructions,
schedule and previous observation. It uses the conversation history, model,
MCP discovery and normal permission checks. **This is not a read-only sandbox.**
An approval request can wait for you just as in an interactive turn. The prompt,
tool activity and response appear in chat. The final reply also becomes the
track report; `NO_CHANGE` advances the schedule without adding an unread finding.
An interrupted turn pauses for review rather than automatically repeating actions.

## Upgrading and running unattended

Upgrade the owner and clients together, stop the old daemon when idle, then
run `zerostack agent start`. The first store write upgrades `tracks.json` to
version 2; older binaries cannot use it. Back it up first if you need to revert.
Old active investigations and new imported investigations start paused with
an unread notice. Review the instructions before `zerostack track resume ID`.
Personal-chat creations need no extra resume. Reminders continue as before.
The old `[agent.check-tools]` setting is accepted but no longer restricts tools.

Disable the old `zerostack-tracks.timer` if installed. For an always-on host,
start `zerostack agent start` at login or boot using a stable installation.
Check `loginctl show-user "$USER" -p Linger` if the user service must survive
logout. The daemon does not install a boot service itself.

`tracks.json` lives under `ZS_DATA_DIR` (normally `~/.local/share/zerostack`).
It stores the personal session UUID, schedules, linked session IDs, pending run
IDs, unread state and up to 12 recent findings per track (4000 characters each).
The session itself uses `personal-agent/` as its working directory and the
ordinary session store for chat. Back up `tracks.json` as private data. Writers
lock a stable sidecar and replace the JSON atomically; malformed or unsupported
snapshots fail closed rather than getting reset.
