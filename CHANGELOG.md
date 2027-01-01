# Changelog

All notable changes to Agentbench are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- Rewind removes the chosen message and everything after it, and nothing runs. Edit and resend replaces them with your new text and files.

### Fixed
- `/clear` no longer lets the supervisor quote your earlier messages back to the agent.

## [0.17.0] - 2026-12-31

Update every worker node together with the primary. The desktop app now needs the FFmpeg and PipeWire libraries on Linux, and automatic pull request reviews need `bubblewrap` and `passt`. Node sessions now use the node's own tools and logins.

### Added
- Video and sound play inside the file preview on desktop and Android, and the preview is larger.
- The chat shows the last lines of a command's output while it runs, on desktop, Android and in the terminal.
- Tool calls are shown whole in the chat, on desktop, Android and in the terminal.
- After a ship the autopilot watches CI. A red main branch is filed as an issue and holds further ships until it is green, while projects that ship only by pull request keep going.
- The merge gate also runs the lint steps of the project's CI.
- Agents can split a task across child sessions: start several at once, wait for their reports and merge each branch back. Child chats are nested under their parent in the apps and the terminal.
- At ship level the autopilot handles pull requests: it reviews new pushes, approves clean ones and asks you before merging, and comments on GitHub issues once their fix is merged.
- A GitHub webhook labels and ranks new issues.
- A session shows when its branch is merging.
- `agentbench speak` turns text into speech from the command line.
- A project can name a setup command for the merge gate (`agentbench projects set-gate-setup`), for tests that need a database or another service.
- A node on an older build of the same version is flagged, and updated once its sessions finish.
- Approval cards can be answered later without holding up the supervisor.
- The API is now v51, with GitHub issues (v49), the merging status (v50) and live command output (v51). The changes are additive and older apps keep working.

### Changed
- Issues with no model level run on the low model.
- Workers no longer have a memory cap unless one is asked for.
- The command proxy from nodes to the primary is gone. Each node reports which tools and logins it has, and work is placed to match.
- Workers can no longer push with git, write into the main checkout or raise their own model.
- The merge gate tests only the changed crates, reuses test runs that already passed, reruns a lone failed test and does not blame a branch for failures the base already has.
- Each session has its own temp and build directories, and they are removed with the session.
- Agent temp files are kept under the system temp folder, no longer in the home folder.
- A project's GPU pin adds to the default one instead of replacing it.
- Agents on worker nodes are no longer told about the REST API, which they cannot reach.
- Speech on the CPU uses a smaller model to read sounds and keeps the busy engine loaded.

### Fixed
- Turns carried on after a restart or a summary no longer end early on a reply that was only summary text or unparsed tool calls.
- Killed, timed out and background commands stop their whole process group and say why they ended.
- The finish gate counts test runs correctly, including background jobs, nextest, Playwright and JavaScript tests, and treats compile errors as red.
- Harness secrets are masked in tool output.
- A second worker is no longer started on an issue that already has one.
- Unreadable pictures are refused with the reason.
- Sending files and fetching to disk work on worker nodes, and long temp paths no longer break tools there.
- Automatic pull request reviews run in a sandbox with private networks blocked, review the whole diff and retry parts that fail.
- The overview loads faster.
- Commands whose output is cut with `head` or `tail` keep their error output, and nextest runs with flag values are counted correctly.
- `systemd-run` no longer expands variables inside the commands agents run.
- Only the real server sweeps leftover session folders.
- Merging a child with uncommitted changes names the files.
- The command guard finds the right worktree.
- Chat header chips wrap properly on narrow screens.

## [0.16.0] - 2026-12-22

Update every worker node together with the primary. A node on another version is refused.

### Added
- A message stuck as sent, failed or waiting can be discarded in the phone, desktop and terminal apps (`/discard` in the terminal) and with `agentbench message discard`. A message the agent already read cannot be discarded.
- A message the server accepted and never sent now shows as failed, with the reason, so you can retry or discard it.
- The API is now v48: queued messages of a session can be listed and discarded. The change is additive and older apps keep working.

### Fixed
- The apps ask for settings again after a reconnect, so a request lost with the connection no longer leaves them unloaded.
- Search is faster because it skips chats that cannot match.
- The overview cache is stored before the next overview request can start, and an overview that cannot be read is fetched again.
- An approval stays listed as open until its closing is saved.
- A server restart note no longer counts as you typing in a session, so it does not take the session away from the supervisor.
- A manual escalate uses `escalate_level`.
- A job killed by the kernel for memory is reported that way.
- CLI commands no longer log the open file limit.
- Several flaky tests were made steady, and the layout sweep runs in CI.

## [0.15.0] - 2026-12-19

### Fixed
- Chats and the overview load much faster. Open messages no longer scan the whole chat, and the disk, work summary and issue work routes are quicker.
- The overview no longer stalls for 30 seconds or more on a busy server. It lists only the issues you need, without their bodies, and shares one cached build between requests.
- The desktop app keeps its connections bounded, so a 1024 descriptor limit no longer stalls it.
- The approval card closes when its turn ends.
- The compaction summary separates your own messages from notices.
- Empty worker slices are cleaned up, and a kernel out of memory kill is named in the log.
- The AUR package lists the window libraries it loads, which fixes a start panic on a clean Arch install.
- The release workflow checks out the ref it was dispatched on.
- A slow server reply, or a server under load, no longer shows as Offline in the phone, desktop and terminal apps. They show Waiting instead, the check interval is a setting, and the terminal app shows timers while it waits.
- The server raises its open file limit at start, so a large number of sessions no longer runs out of files.
- A follow-up sent to a worker is delivered, or kept open and flagged, and is never dropped silently. Follow-ups judged before a turn ends are delivered.
- When a session you drive yourself ends a turn, the supervisor is told.
- `switch_model` works for native agents.
- Language servers without marker files are matched by file extension, and the disk sweep only removes worktrees agentbench created.

### Added
- Linux archives include the desktop file and icon, and releases are published to the AUR.
- The API is now v47: the overview and issues answer 304 when nothing changed, and the app sends If-None-Match. The change is additive and older apps keep working.
- The window writes a log file and runs a stall watchdog. `agentbench stall-check` runs it headless and prints every stall.
- `agentbench-server fds` shows open descriptors by type, and `agentbench-server routes` and `api-timing` list the routes and time them.

## [0.14.4] - 2026-12-15

### Added
- Slow command warning. A worker is told when a command runs over 60 seconds, and when too much of the session goes on re-running broad build and test commands after edits. The 60 seconds and the 50 percent share are settings (`slow_secs`, `cycle_share_pct`), the label `command-heavy` on an issue turns the share warning off, and the work record shows the command shares.
- `agentbench issue work` shows three command shares for a session (check cycles, narrow runs, other commands) with the slow command count, and `--recompute` rebuilds the phase times from the stored messages of sessions that still exist (`--all` redoes rows that already have them).
- Finish gate. When a worker's reply ends in a DONE line (BLOCKED is not gated), the harness checks for the gate summary, a red then green run for a bug fix, a clean duplicate check, and no admitted skipped gate. A reply that misses one goes back to the worker without a supervisor round. The gate command is the project's `finish_gate` setting, or `cargo test` when the repo has a Cargo.toml.
- An issue with no model level starts on the low model. A higher level is used when it is set on the issue, or when a stuck or twice failed worker is escalated.
- `agentbench issue work` names more phases: queued, idle between turns, judge wait, merge wait and no live session, so time no longer goes unaccounted.
- `agentbench issue work --summary` groups by `--by kind` and `--by model`.
- A worker with open todo items is continued instead of being judged.

### Fixed
- The issues API pages past 500 issues with `offset`.
- The quota chip and the cost button on the phone header have a larger tap area, the quota row has more space above it, and the phone header is 6 px taller.
- The first paint now waits for fonts to settle, and a dead font scan no longer holds it.

### Changed
- The API is still v45. The new issue work and settings fields have serde defaults, so the change is additive and the compat fixtures were not re-recorded.

## [0.14.3] - 2026-12-15

### Fixed
- The phone app no longer keeps reconnecting. The overview now sends open issues as short summaries, and an issue's body and the done issues load when you open them. A slow download no longer counts as a disconnect: only a read that stalls does.
- The phone header is shorter: one row of tabs, one quota strip, windows with the same numbers shown once, and no empty row.

### Changed
- The API is v45 and the change is additive: the overview carries open issue summaries, and bodies and done issues are fetched on demand. Older apps still get the full overview.

## [0.14.2] - 2026-12-14

### Added
- Shared device leases. A project can list shared hardware, such as a TV or a Pi, and a session takes a lease on a device before it touches it. Use `agentbench device acquire|release|status|steal`, and set a project's devices with `agentbench projects set-devices`. A command that touches a held device is refused and the refusal names the holder. The lease ends when the holder session stops, fails or is closed. See docs/devices.md.
- The supervisor overview has a line for each held device with its holder and age, and the project page lists each device as free or held.
- A project whose folder was renamed or moved can be pointed at the new place with `agentbench projects set-path`, and a session in a renamed worktree can be revived.
- A session whose worktree is gone shows a "this worktree is gone" notice instead of failing quietly.
- The supervisor chat now loads your SUPERVISOR.md rules file into its prompt on every turn.

### Changed
- The API is v44 and the change is additive: devices on a project, leases on the overview and the project path. Older apps keep working.

### Fixed
- The phone chat stays still when one request fails, instead of jumping or clearing.

## [0.14.1] - 2026-12-12

### Added
- Every issue records its time per phase: planning, working (split into model, edits, reads, build and test, shell and other tools), waiting for review, waiting on the model provider and waiting on the harness. The issue view and the terminal app show the phase line, and active time leaves the provider and harness waits out. `agentbench issue work --recompute` rebuilds the times from stored messages.
- When sessions wait on the model route, the autopilot says so once, with the time it expects the route back, and the supervisor's check in on a worker mentions the wait and slow planning.
- An intentional load list for the pressure watch: process names whose load is on purpose, such as a miner at idle priority. Their share is taken off the readings, so they never shrink the worker cap or message workers. Set it with `agentbench autopilot set --intentional`, in the API as `pressure_intentional`, or in the supervisor's autopilot tool. See docs/pressure.md.

### Changed
- Under load the autopilot no longer asks workers to wait. It tells them what it measured and to run heavy builds under `nice` and a memory limit.
- The stuck check leaves provider and harness waits out of a session's quiet time, so a session waiting on the model is not called stuck.
- Slash commands (`/model`, `/thinking`, `/title`, `/clear`, `/compact`) are stored as messages you sent, so they end Delivered like any other message. A refused command shows Failed with the server's reason and can be retried.
- The API is v40 and the change is additive: phase times in each issue's work record and the intentional load list on the autopilot settings. Older apps keep working.
- The desktop UI tests no longer depend on the fonts, clipboard or display of the machine running them, and they run in CI.

### Fixed
- A message is painted once in the chat. The stored row wins over the outbox copy and the server's queued line, so a sent message no longer shows twice.
- A message sent to a running session no longer leaves a Sent copy behind after you press Stop. The stop reply names the dropped messages, and every window removes them. A notice row says a queued message was taken back.
- Sending a message no longer switches off following at the bottom of the chat. An Autoscroll paused chip and a Jump to latest button show when following is off. Set AGENTBENCH_TRACE_SCROLL=1 to log when following changes.
- A message held while the server restarts keeps its id, so it is not shown twice.
- The delivery marks keep a constant row height.

## [0.14.0] - 2026-12-11

### Added
- Android and phone: every message you send shows Sending, Sent, Delivered, Failed or Waiting for network, with Retry, and a retry never sends the message twice.
- Android and phone: the chat opens on the latest page (about 40 messages, not the whole history) with a cached copy, and shows a Reconnecting state while the server is out of reach.
- Android and phone: the delivery marks are drawn as shapes, so no phone font can turn them into boxes.
- Terminal app: sent messages say (sending), (sent), (delivered), (failed) and (waiting for network).

### Changed
- Server: a copy of the store runs no agents. A restored backup or the install check can no longer resume turns or run tools. Only the server that owns the store runs agents; `AGENTBENCH_NO_RESUME` keeps a copy from resuming and `AGENTBENCH_ADOPT_STORE` lets a moved store take ownership.
- The API is v39 and the change is additive: client message ids, a `{duplicate}` answer for a repeated send, and `agents_disabled` in the server info. Older apps keep working (`MIN_CLIENT_API` stays 1).

## [0.13.0] - 2026-12-11

### Added
- Android and phone: a spoken conversation mode with a talk button, so you can speak to an agent and hear it answer on the phone.
- Android and phone: the headset button starts and stops talking, and the app takes and gives back audio focus so music and calls are not trampled.
- Android and phone: speech requests use the pinned server certificate, so voice works over the https pairing.
- Phone: buttons and keys have touch slop, so a tap that lands a little off a small key still hits it, while a tap between two neighbours goes to the nearer one.
- Load readers for macOS and Windows, so the host load numbers work on every platform, not only Linux.
- The autopilot admits work by sustained load lines for disk, cpu and memory. Below the lines it runs at the full cap, and the lines are settings in the app, the terminal and the command line.
- Scripts that check an install before and after it replaces the server (`scripts/install-check.sh`, `scripts/post-install-check.sh`) and a gate check script for each platform.
- Turn states and a lease on each turn, documented in docs/development.md.

### Changed
- A server restart no longer lets a second copy of a worker start for the same session.
- The server runs far fewer git commands: status and ancestry results are cached, and the number of spawned processes is counted and bounded.
- The server no longer writes temporary pages on every poll.
- Judge requests are dropped for sessions that are closed or already judged, and the supervisor's open items close when the user owns the question.
- A just started session stays in the list through a stale overview.
- The rollback text in the install check names `agentbench-server restart`.

### Fixed
- A deadlock in the pressure state lookup.
- The live Linux reader never filled the disk busy reading, so disk pressure was blind.
- The open row, reply and done line under a chat message is drawn correctly.
- The header top margin no longer overflows on narrow screens.
- The server frees its store when it stops, and server tests no longer depend on the machine's git settings or on the session environment.

## [0.12.0] - 2026-12-09

### Added
- Cluster nodes: another machine can run workers for the server. Pair it with a link, the server pins its certificate, and the Nodes view shows each node with its running sessions, cap, last placement and capabilities. Nodes can be forgotten, link drops are survived, and a session on a lost node is held instead of failed. Linux, macOS and Windows nodes report their temperature, memory and disk readings.
- Node workers run git, gh, code, browser and mcp calls through a command proxy on the primary, with an allow list of commands and options. Only reads are allowed for `gh pr` and `gh issue`.
- Rewind a chat to an earlier message, or edit a message and send it again. The rewound turns collapse into a marker in the desktop, phone and terminal apps, and agents can rewind only when the flag allows it.
- A copy button on files an agent sends, and in the viewer.
- A waiting for GPU label on issues that wait for a free GPU, with a filter, a chip and a count.
- A worker memory cap that follows the host: workers share a systemd slice sized to the memory the rest of the desktop leaves free, with a setting in the app.
- Host pressure bars on the desktop, phone and terminal name the sessions and processes that cause the stall, and a pressure notice is per host.
- A loop guard: a tool call that repeats with the same result is stopped, and a fourth repeat ends the turn.
- Spoken messages are tagged as speech in the chat.
- Icons on the chat rows for rewind and edit, and a phone status line with the frame stats overlay as a setting.
- The server trims freed memory and caps malloc arenas, so a long running server stays smaller.
- A per issue work record with estimates, shown in a Work section and a table in the app.
- Workspace icons can be set from a picker, including SVG and ICO files.
- The release workflow downloads only the build artifacts.
- API 37.
- Build directories are inventoried and reclaimed by idle time and under disk pressure: shared project, hand named and closed session directories, never live, linked, foreign or non child paths. `agentbench disk`, `agentbench disk sweep` (dry run unless `--yes`), a Disk panel in Settings, `GET /api/disk`, `POST /api/disk/sweep`, API 36. See docs/disk.md.
- Host pressure counts only the disks workers use for io stalls (worktrees, build dir, temp, swap, agentbench home), names the device and mounts in the notice, and shows an ignored busy disk such as a data pool as ignored. New `io_devices` readings and `ignored` field, no API bump. See docs/pressure.md.
- Replies: any message can be replied to, by the user (`reply_to` on `POST /api/sessions/{id}/messages`, a reply key in the app, `r` in the terminal) and by the supervisor (the `reply_to` tool with status answered, logged, declined or later). The old questions answered log is replaced by an open messages list with a count, a quoted reply chip and a phone sheet; open messages come from the chat itself. API 35. See docs/replies.md.
- Nodes report capabilities (gpu, gpu_run, cuda_tools, android, mac_ssh, win_ssh, data_disk, core_disk, fonts, display_tools, gh_auth, ram_gb). Issues get needs from a keyword table and a per project setting (`projects set-needs`), placement only uses hosts that have them, `start_session` with a node is refused when it lacks one unless forced, and a node session that reports a missing tool is moved to another host. See docs/cluster.md.
- A chat view filter (everything, text and tools, text only) with a count line for each hidden run, kept per chat, and a search box in the chat (`Ctrl+F`, `/` in the terminal) with an all chats scope served by `GET /api/search`, API 34. See docs/chat.md.
- Quota chips show the reset countdown inline (`5h 36% resets 4h12m`), mark stale readings with a dot, and a tap opens a sheet with the clock time in UTC and local time, the pace line and the spend, so phones no longer need hover.
- Approvals for restart, risky actions, merges, sessions in another project and automation changes are typed cards with facts the server computes and fixed choices, in the desktop, phone and terminal clients. `GET /api/approvals`, `POST /api/approvals/{id}`, API 33. See docs/approvals.md.
- The server serves https with a self signed certificate it makes on first start. The window pins it: the pairing link carries the fingerprint (`fp`), adding a workspace by hand asks to trust the certificate once, and a changed certificate is refused with both fingerprints; settings offers "trust new certificate" after the token is typed again. `agentbench-server tls fingerprint` and `tls rotate`, `--fingerprint` / `AGENTBENCH_FINGERPRINT`, a pairing link accepted as `--url`, `[tls]` settings, `tls_warnings` in `/health`, and the key file restricted to the account and Administrators on Windows.

### Changed
- A worker that dies from a signal reports exit 128 plus the signal instead of minus one.
- The triage review panel and run are removed.
- Settings no longer lists levels or projects, and projects can be renamed.
- An answer to an idle worker resumes it. Workers paused by pressure resume instead of being judged, and a user driven turn no longer triggers a judge request.
- Board cards and the backlog fold were fixed on the phone, and quota chips, the status line and folded rows keep a full tap height.

### Upgrade
- Workspaces that reach the server over plain http from another machine (the phone, the Windows box) stop connecting. Pair again with the https link from `agentbench-server connect`, or set `[tls] allow_plain = true`. The server logs `plain http refused from <addr>; pair again or set [tls] allow_plain` once per address.

## [0.11.0] - 2026-12-01

### Added
- Hands free voice: an open microphone with barge in, echo cancelling, and replies through a duplex model that stays quiet until you speak. Push to talk takes can be sent on their own after a countdown, with the quiet length, countdown and its notice configurable.
- A questions log for the supervisor chat: every question, answer, judge verdict and file in one panel that filters and exports to markdown.
- Projects on plain folders without git, with a single checkout and no worktrees.
- A shell setting on Windows picks powershell, cmd, bash or git bash for every tool that runs a command.
- `save_file` copies a file into the workspace and names itself in guard messages.
- A workspace Docker image for the server.
- `agentbench connect` prints a link and the add workspace dialog accepts a pasted one.
- GitHub release writes (`gh release`) now need approval too, and a worker can never push to main or master; the supervisor chat still can.
- API version 22.

### Changed
- Voice input and read aloud run in the inference-bench engine. The server starts `inference-bench-server` as a child process on a GPU (or the CPU) on the first speech request and passes `/v1/audio/*` to it; the window's "this device" voice input posts to the server on this machine. The routes take and answer what they did before, so phones, the web build and other clients change nothing. `[speech]` in `agentbench.toml` sets `gpu`, `cpu`, `program` and `idle_secs`.
- A worker's whole process tree (agent CLI turns, bash, background jobs and everything cargo spawns) runs in a transient systemd scope under `agentbench-workers.slice`, with MemoryMax set to MemTotal less what the rest of the desktop uses, so a runaway test is killed alone. The host pressure watch also reads the full memory stall and tells running workers to pause when memory stalls.
- A secret value of 8 or more characters is hidden from every later tool result, and a secret placeholder inside `systemd-run`, `logger` or `docker run` is refused so the value never reaches the journal or process list.
- A turn loads a chat only from its last summary, not the whole transcript.
- `web_search` scores providers per query and falls back when one returns junk, keeps sources only for code symbols and model names, and has a status page, a test search and provider settings.
- Idle projects pause after an hour and come back with a Resume key; a project whose model provider is unavailable shows a paused state and the autopilot retries it with backoff.
- Windows: the default shell is powershell, commands are sent as base64 so the code page cannot garble them, background jobs run in Windows job objects, paths with 8.3 short names and UNC paths are handled, and agent-core and agent-native build and pass their tests.
- Language servers start lazily under a host cap and stop when the host is under pressure; MCP and LSP children are tracked in the job objects.
- Merged and clean worktrees are swept, a worker's build dir is deleted with its worktree, and a project start holds when disk is low.
- A tool call that fails the same way again and again is stopped by a loop guard.
- An identical tool call that returns the same result three times in a row, with no text or thinking between, is not run the third time and gets a looping notice; a fourth ends the turn and the check_in and judge request say the session was looping.

### Removed
- Candle, Kokoro and the in-process Whisper and Phonon, with the `cuda`, `metal` and `local-speech` features and the CUDA toolkit in the release builds. `speech.backend = "candle"` is refused with a message.

## [0.10.0] - 2026-11-25

### Added
- GitHub as the place work lives. Issues and pull requests are mirrored through `gh` (`agentbench github`, a Pull requests and an Outbox tab in the app, an optional webhook). Text from people who are not trusted can never carry instructions to a worker, and every write to GitHub goes through one outbox that is draft by default, can post only trusted rows in auto mode, never merges by itself, and has a kill switch and an hourly cap. Ready issues start a worker and the finished branch opens a pull request that closes the issue. Pull requests are reviewed on the high model; only the owner can merge, and only the exact head the owner approved.
- The merge tool finds the repository's default branch, merges in a temporary worktree, and opens a pull request when the branch is protected. A failed merge tells the worker, retries with backoff and checks the push really landed. A dirty main checkout sends a message to the supervisor, which has a `main_checkout` tool to commit, stash or reset paths.
- The autopilot backs off under sustained load. It reads CPU, memory and disk pressure, free memory and swap every 10 seconds; after a minute of strain it halves the number of new workers, after 30 seconds of heavy strain it starts none and tells each running worker once to pause test and build runs, and it recovers one worker every two minutes after five quiet minutes. It names the device that holds the swapfile. `autopilot_pressure = off` turns it off.
- The autopilot judges issues with no goal against the vision before it starts them.
- Spoken conversation with the supervisor on the desktop: speech in and out, barge in, and a voice mode for worker reports.
- A restart command (`agentbench-server restart`, a button in settings and an optional `restart_server` tool) that waits for running turns to finish before it restarts and says how many finished and how many were interrupted.
- A max tokens setting per model, and an automatic continuation when a reply is cut off by the output limit.
- Background shell jobs run in a memory capped scope, so a runaway build is killed and says so instead of taking the host down.
- The supervisor's open items are tracked so a reply is not forgotten, and notes written from the supervisor chat that apply to every project wait for your confirmation.
- Android: chats that the supervisor or the autopilot handle no longer raise a notification for every state change. A setting turns them back on.
- Windows: agent-core and agent-native build and pass their tests.
- API version 15.

### Changed
- The notes tables are gone. The first start writes `legacy-notes-<timestamp>.json` in the data folder with every note and version it held; keep that file.
- `file_issue` with no state now files into the backlog, as its schema says, and no longer starts a worker.
- Workers report in the last line of their reply and no longer send a message to their parent.

### Added (model levels)
- Issues carry a model level (`low`, `med`, `high`, or the label `model:high`). The autopilot starts the worker on that level's model from a per-project table, never on a cheaper one. `file_issue`, `update_issue`, the CLI (`agentbench issue`) and the app edit it. API version 9.

### Fixed
- Flaky UI and sweep tests that failed under load now wait for their state, and the `owner approves and merges` guard no longer matches a word in a grep.
- The context window is read from a server that lists the model under another name (a provider prefix, other case, or the only model served), and a web page at `/props` no longer counts as an answer. A server that says nothing now gets a 1M window instead of 128k, so compaction stops firing early.

## [0.9.2] - 2026-11-20

### Fixed
- The Windows build compiles again: the native agent's memory limit reads `/proc` on Linux only and is not enforced on other systems. 0.9.1 was never published because of this.

## [0.9.1] - 2026-11-19

### Added
- `auto_close` in the `autopilot` tool, `AutopilotState`/`AutopilotPatch` and the app's autopilot panel ("close merged sessions").
- A `parked` label keeps a goal-linked todo issue from being started by the autopilot.
- `update_issue {project}` moves an issue to another project.
- A 400 that lists the accepted `reasoning_effort` values is retried with the nearest accepted one.

### Fixed
- Android: no alerts for chats the supervisor or autopilot handles. Each row of the attention feed (`/api/changes?kinds=attention`) carries an optional `managed` boolean, true when the chat has a parent session or is an autopilot worker; older apps ignore it. A new setting, "handled chats", brings the alerts back.
- Android: the background watcher polls a status-only diff feed (`/api/changes?kinds=attention`) instead of re-downloading the full overview on every session change; about 200 bytes a minute while agents run, where it was megabytes a minute. Needs a v0.9.1 server.
- Done and merged sessions are closed by default at ship and above, with their worktree and merged branch.
- Sessions started with `start_session {issue}` join the autopilot, so one path runs judge, review, merge, done and close. `merge_branch` marks the issue done and closes the session too, and says "already merged" instead of a push error when the branch is already in origin.
- A worker no longer sends the supervisor two judge requests for one head, and a DONE message to the parent is folded into the turn-end report.
- A leftover clean worktree is recreated instead of blocking the issue forever; one with commits is reused; a dirty one is refused.
- `file_issue {project}` from a normal session files in that project when the user has allowed it for `start_session`, and fails otherwise instead of silently filing in the chat's own project.
- The supervisor role text describes the single pipeline.

### Changed
- `close_session` now tidies up: when the closed session was the last one in its worktree, a clean worktree is removed and its branch deleted if merged. A dirty tree or unmerged branch is kept and the result says why. `close_session {worktree}` or `{branch}` closes a worktree with no session left. Closing a chat in the app follows the same rule.

### Removed
- The `cleanup_worktree` tool, replaced by `close_session`.

## [0.9.0] - 2026-11-17

### Added
- Workspaces: the app connects to several agentbench servers at once, with a workspace bar to switch between them. Each server keeps its own projects, sessions, supervisor and autopilot.
- The supervisor can ask you to add a project (`add_project`): a confirm card in the app creates, imports or clones it only when you accept.
- Shared chat widgets (transcript entries, viewer, composer box, form fields) live in the new `agent-ui` crate, alongside `agent-core`, `agent-native` and `agent-voice`, so other Bench Suite apps draw chats the same way.

### Changed
- A quota pause no longer shows as needs you: the session stays running, reads "paused for quota until HH:MM" and sends no needs-you notice. A far Retry-After is capped by the quota endpoint's own reading, and a 503 retries instead of pausing.
- A provider 5xx or overloaded error sent inside a 200 stream (yalr "Server error ... 503") now retries like an HTTP 5xx instead of failing the turn. 4xx refusals stay fatal.
- Quota notices go only to sessions on the quota's model, are sent once per window (5 minute drift tolerance), and are limited to one per session per model per 30 minutes, with an immediate notice when the quota becomes exhausted.
- A session paused on a quota error now wakes as soon as a quota poll or a queued message finds the model has headroom, instead of sleeping until the 7d reset. The pause time is the earliest moment the model is free.
- A child session can `send_message` to and read its own parent even when the parent is the supervisor in another project. Every child's first message now starts with `PARENT=<parent id>`, so workers know who to report to. The autopilot already sets the supervisor as parent.
- Every session started by another session (the supervisor, the autopilot or any agent) records its parent, and the parent is told each time the child's turn ends, with no `watch_session` call. `list_sessions` shows `parent` and `children`. A child waiting on a question also tells a non-supervisor parent. The app shows a "child of" chip in the chat header that opens the parent, a children count on the parent, and the parent's name on the session row.
- Release and adopt: **take control** in a session's menu (and `POST /api/sessions/{id}/release`, or the supervisor's `unwatch_session`) clears its parent and watches and drops it from the autopilot, so nothing messages, judges, nudges or merges it, and the list shows it as user controlled. **hand back to supervisor** (`POST /api/sessions/{id}/adopt`, or `watch_session` with `adopt: true`) puts it back under the supervisor and the autopilot.
- A native chat that sits idle (4 minutes by default, under the provider's prompt cache lifetime) with its context past 50% has its oldest part folded into a section summary in the background, keeping the newest 40% word for word. Section summaries stack and are never summarised again, so the start of the prompt stays byte-stable, and a fold never cuts a tool call from its result. A message arriving during a fold waits for it, and stopping drops it. A fold also runs before the full compaction at 80%, which is now the last resort. The three settings are under agent settings; the chat shows a notice and the section summary. Claude and Codex manage their own context, so they keep their own behaviour.
- Each project has a vision: a summary, ordered goals and non-goals, with every version kept. Issues link to a goal or are marked off vision. The supervisor judges work against the vision and its `set_vision` is a proposal you confirm, workers read it in their brief, and the autopilot only starts todo issues linked to an active goal, idling in projects with no vision. The projects page has a Vision panel, issue cards show a goal chip, and the board can group by goal.

## [0.8.4] - 2026-11-09

### Changed
- A supervisor model setting (in settings, under providers) changes the model the supervisor runs on without a provider entry. The default is still high, and a provider's own supervisor model still wins.

### Fixed
- The window's saves reach the server in the order they were made, so finishing the setup no longer loses the chosen model, and a paste into a field no longer takes text meant for another window.
- Android: the paired server is kept when the app is closed, swiped away or killed. It is written to its own file the moment pairing succeeds, instead of only when the app exits cleanly.
- After a WiFi to mobile data switch the app and its background watch reconnect at once. The header shows "reconnecting in Ns" or "offline" while the server can't be reached, retries after 1, 2, 5, 10 and 30 s, and the watch notification says the same.

## [0.8.3] - 2026-11-09

### Fixed
- Android: opening the app again after closing it works. The background sync and watch services run in their own process, and the window process ends with its activity, so a relaunch starts clean and the keyboard wakes the new window.
- Android: the keyboard no longer pops up while speech is written into the draft. Only a tap on a text field brings it up, and a keyboard you put away stays away while dictation text arrives.
- Tests that make git commits turn off commit signing, so they pass on machines that sign commits by default.

### Changed
- The supervisor always runs on the supervisor model. It no longer gets the `switch_model` tool, `/model` in its chat cannot move it to another model, and the chat header says it is pinned. Settings describe the model levels as being for worker chats.

## [0.8.2] - 2026-11-07

### Fixed
- Android typing is no longer laggy and backspace works: the keyboard keeps a real copy of the field's text, wakes the app on every change and sends one edit per change, so delete, held delete, delete while composing, autocorrect and the clipboard chip all behave.
- A request that outgrows the router's body limit is fitted to a size budget and recovered after a 413, pictures are shrunk to 1568 px (PNG only with alpha), and HTML error pages show as one line.

### Added
- A large file preview modal for sent files, with an open-externally button on desktop.

## [0.8.1] - 2026-11-06

### Fixed
- Android paste works: the long-press menu Paste, Copy and Cut use the system clipboard, and the keyboard clipboard chip and IME text input go through a real input view.

### Changed
- `packaging/android/build.sh` is the only Android build (debug, release, `ABI=x86_64` for the emulator) and fails if the APK lacks the Kotlin classes or the ABI library. `cargo apk` is no longer used.

## [0.8.0] - 2026-11-01

### Added
- Agents can send you files with the `send_file` tool. They show in the chat with previews (pictures, text, markdown, code) and a save button, which writes to Downloads on Android.

### Changed
- The notification at the bottom of the window is now a toast with a fixed width range, and its dismiss button no longer wraps.

## [0.7.0] - 2026-11-01

### Added
- The Issues tab is a board with a column per state, session data on each card (agent, status, model, turns, cost, context), search, label filter and sort, and drag between columns.
- An issue pane with the description, comments, live transcript and composer, and an "issues first" setting that opens on the board and shows chats inside their issue.
- Auto-run: with `autorun` on (`PUT /api/settings/autorun`), moving an issue to todo starts an agent on it and moving it to review sends a desktop notice.
- Orchestration guidance in the agent brief for parents that start worker sessions and workers that report back.

### Fixed
- Attaching files on Android: the attach key opens the system file picker.

## [0.6.1] - 2026-10-31

### Changed
- egui and eframe 0.37, which keeps the window running on Wayland when its workspace is hidden.

## [0.6.0] - 2026-10-29

### Added
- MCP servers for the built in agent, from `~/.agents/mcp.json` and a worktree's `.mcp.json`, over stdio or streamable HTTP. One `mcp` tool lists the servers, lists a server's tools and calls them; a server starts when first used and pictures it sends back reach the model. The client is egui_bench 0.8.1's `mcp` feature.
- `browser` for the built in agent: drives a real browser over the DevTools protocol and answers with the page as a text grid of numbered links, buttons and fields to act on, instead of pictures. `set_browser_target` points it at your own running browser instead of a private headless one; it then works in a tab of its own.
- `cleanup_worktree` for the built in agent: removes a finished worktree, every chat session in it, and its branch if merged.

### Changed
- A picture wider or taller than 2048 pixels is shrunk before the model sees it, and if the model server still refuses a picture, it is taken out and the request sent again.
- The last of the foreman names are gone: `FOREMAN_*` variables, a `~/.local/share/foreman` folder and `foreman.db` are no longer read. Rename the folder to `agentbench` and set `AGENTBENCH_*` before upgrading an install from before 0.2.0. The worktree flag in the API is `owned`, not `created_by_agentbench`.

### Fixed
- A tool result saved twice for one call is replayed once, so the model server no longer refuses the chat.

## [0.5.0] - 2026-10-29

### Changed
- Native agent chats are stored as the exact messages sent to the model, and the window and the phone build the transcript from them. Old native chats are converted once when the server starts. An app older than 0.5.0 cannot read these chats, so update the phone and the window with the server.
- Messages sent while the agent is busy wait on the server instead of in the transcript, and stopping the turn puts the unread ones back in the composer. `POST /api/sessions/{id}/interrupt` replies `{interrupted, queued}`.
- Sessions that were running or waiting when the server stopped carry on when it starts again, and a tool call cut off part way is answered before the next prompt.
- A thinking effort setting, per agent and per model level, sent as `reasoning_effort`, and `/thinking` to change it for one chat. The status line shows the model's thinking.
- The built in agent is told its model levels and pointed at the top one after three failed calls in a row, and is steered to `code_find` and `code_outline` when a language server can answer.
- Tool calls stop after 10 minutes, and bash returns when a background job keeps its pipes open.
- A stream that ends early or with no answer is retried, and one that hits the output limit is retried with less thinking.
- Web search falls back to Bing and then Brave.
- A project can have 100 busy sessions.
- `cuda` is a default feature of the window and the server, so a plain `cargo install` or `cargo build` runs speech on an NVIDIA card. Mac, Android, web and arm Linux builds pass `--no-default-features`.
- The built in agent's web, code, background job, skills directory and checklist tools come from egui_bench 0.8, which now has them for every bench app; agentbench keeps running them as the user in the worktree. Its own copies are gone.

### Added
- `find_skills` for the built in agent: searches the skills.sh directory and gives each result's install count, page and install command, so an agent short of know-how can look for a skill. It only searches; the brief tells the agent to ask you before installing one.
- `agentbench chat`, a terminal chat with any agent, for odd jobs that belong to no repository. It opens in your home folder like a chat from the window, shares the server, and shows the same transcript: markdown, tool calls (ctrl+o opens their output), thinking, questions you answer with the arrow keys, and the model, context fill and cost in the status line. `-c` carries on with the latest chat, `/resume` picks an older one, and the same slash commands work (`/model`, `/thinking`, `/compact`, `/title`, `/new`, `/close`). `--agent`, `--model` and `--project` choose where it goes, and `--url` with `--token` uses a server on another machine. Leaving does not stop the agent.
- LSP diagnostics the agent gets after an edit show in the transcript.
- In the composer, up recalls the last message and ctrl+c clears it. End, or the latest button, jumps to the bottom of the chat.

## [0.4.0] - 2026-10-24

### Changed
- The window and the phone take the speech models and the read-aloud voices from the agentbench server (`GET /v1/audio/models` and `/v1/audio/voices`) instead of a list built into the app, so a model or voice added to the server shows up without a new app release. A choice the app has never heard of is kept. This device's own Whisper still offers only the models it can run.
- Read aloud uses Phonon instead of Kokoro: it reads numbers, versions, dates, units and URLs the way a person would ("0.3.2" is "zero point three point two", not three pauses), and in a test of agent replies it made no word errors where Kokoro made 6%. The model is about 100 MB, run through candle (`egui_bench::speech::phonon`, ported from gradium's `ptts` and checked against it step by step), and on a GPU it makes 21 seconds of speech in 0.4. It streams a frame at a time, so the first sound comes almost at once. There are 25 voices, American and British; pick one under settings, voice. A voice chosen before (a Kokoro voice) falls back to the default, Hadley.
- When the native agent reads a sound file it gets the words in it, transcribed by the server's Whisper, instead of the sound. Most models behind a router take no audio, and sending some made the router refuse the whole turn. The agent is told it has the words and not the voice.

### Fixed
- A turn that the model server refused part way, with an error sent inside a stream that had already started, now ends with that error instead of in silence.

## [0.3.2] - 2026-10-24

### Added
- The Mac release build runs voice input and read aloud on the Apple GPU through Metal (feature `metal`, from egui_bench 0.6.1). On an M1 Pro, Kokoro makes 7.3 s of speech in 2.3 s, against 3.4 s on the processor.
- The native agent reads the standing instructions in `~/.agents/AGENTS.md`.

### Fixed
- The Windows release build with CUDA: it is built on Windows Server 2022, since CUDA 12.8 refuses the newer Visual Studio on the latest runner. 0.3.1 has no release because of this.

## [0.3.1] - 2026-10-24

### Changed
- The Linux x86_64 and Windows release builds have CUDA in them, as waveshark's do: on a machine with an NVIDIA card and the CUDA 12 runtime, voice input and read aloud run on the GPU. They still start, and run speech on the CPU, on a machine with no card. The arm and Mac builds are unchanged.

### Fixed
- The Android app builds again: 0.3.0 has no APK because of this.

## [0.3.0] - 2026-10-24

### Added
- **Code tools** for the native agent, built on language servers (Rust, Go, TypeScript/JavaScript, Python, C/C++, Zig, Dart and Lua out of the box, any other from `[[code.lsp]]` in `agentbench.toml`). The languages a project uses are detected from its `Cargo.toml`, `go.mod`, `package.json` and the like, and each server runs from the outermost folder that language was found in, so a repo with a Go backend and a web frontend gets both. `agentbench-server code [folder]` shows what was found and what is missing. `code_outline` breaks a file or folder into its units, `code_find` gets a function, struct, enum or other unit by exact name with its source and every unit that uses it, and `code_diagnostics` lists a file's errors. After the agent edits a file, the server's errors in it are added to the chat as a message from the harness, so it sees them without building.
- The chat's status line lists the project's language servers, each in its own colour: green when ready, amber while starting or indexing, grey when not installed, red when it failed. Hover for the folder each runs in and, for a missing one, the command that installs it. The server is shown first, then the model and context, so a narrow line drops the cache and the server name before it drops these.
- **Read aloud.** Every reply has a "read aloud" link under it. The agentbench server says it with Kokoro, a voice model ported from waveshark's `tts` crate, and streams it back a sentence at a time while the window plays it, so the first words start in about a tenth of a second on a GPU instead of after the whole reply is made. Press the link again to stop. A server too old to read aloud now says so instead of doing nothing. Markdown is read as words: links as their text, code blocks and URLs left out. Pick the voice under settings, voice, read aloud. It is not available in the browser build.
- The server has a text to speech endpoint like the one for speech to text: `POST /v1/audio/speech` takes OpenAI's `{"input", "voice"}` and answers a WAV, and `GET /v1/audio/voices` lists the voices. `"response_format": "pcm"` streams raw 16 bit samples (rate in `x-sample-rate`) a sentence at a time as they are made, and `GET /v1/audio/status` says whether speech runs on the GPU or the CPU. Both need the token, so a phone or another window can use a remote server. The model (about 330 MB) and each voice are fetched from Hugging Face the first time, into `models/kokoro` in the data folder (an existing folder from waveshark can be copied or linked there), and stay loaded, on the GPU when the server was built with CUDA.
- The agent's current checklist is pinned above a chat, so what it is working on shows without reading the transcript. Click its header to fold it; it starts folded on a phone or in a tile. Claude's `TodoWrite` is drawn too.

### Changed
- Settings, voice now shows where speech runs: the server's read aloud and voice input, and this device's own Whisper, each on the GPU or the CPU.
- Speech to text and text to speech now live in `egui_bench` 0.6 (`voice` for the helpers and an OpenAI audio client, feature `speech` for the Whisper and Kokoro models), so the other bench apps can use them. The `agentbench-speech` crate is gone, and so are the audio helpers in `agentbench-core`. Nothing changes for you.
- Voice input waits for 3 seconds of silence before it ends a take, up from 1, so a pause to think does not cut you off.

## [0.1.2] - 2026-10-23

- A built-in **chats** project, first in the list, for chats that belong to no git repository: parse files, run skills, odd jobs. It has a "new chat in ~" row, and its chats start in your home folder with a shorter brief (no branches or worktrees). It is made by the server at startup, cannot be removed, is never scanned for worktrees, and issues cannot be filed against it.

- A bash command is always shown whole and wrapped under the tool's name, whether the row is open or not, since it is the riskiest thing an agent does. It used to be cut to one line.

- Releases include a signed Android APK (`agentbench-<tag>-android-arm64.apk`), built by the release workflow with `packaging/android/build.sh`. A phone that has a debug build installed has to uninstall it first, because Android will not change an app's signing key.

### Fixed
- Long chats are much faster to draw, most of all on a phone. Only the messages in view (and a
  screenful either side) are laid out; the others are given the height they were last measured at.
  Resizing the window or changing the text size keeps the old heights, scaled to the new width, as
  a guess for what is out of sight, so only the visible messages are laid out again and resizing
  is near-instant. The transcript is no longer cloned every frame, and the markdown cache is only
  swept when it has grown large. A 400-message chat took 7 ms to draw when idle, 16 ms while
  scrolling and 16 ms while resizing, on a desktop and in the phone layout; it now takes 0.1 ms,
  0.4 ms and 0.4 ms. Opening a long chat still lays every message out once (about 20 ms).

### Changed
- Settings are split into four tabs: general, speech, agent and titles.
- The CUDA build loads the CUDA runtime when the window starts instead of linking it, the way
  WaveShark does. One `--features cuda` build runs on a machine with no NVIDIA runtime and reads
  speech on the CPU there. `.cargo/config.toml` builds the kernels as PTX for compute 8.0, which
  the driver finishes for any later card.
- Voice input offers the larger Whisper models: small, medium and distil medium in English, the
  multilingual tiny to medium, and large v3, large v3 turbo and distil large v3. They run on an
  NVIDIA card when agentbench is built with `--features cuda`, which the default build is not.
- Agentbench is licensed under the GPL-3.0 instead of the MIT license.

### Added
- A grid of chats: the keys beside **settings** tile the chat area as 1, 2x1, 1x2, 2x2 or 3x2.
  One tile is focused (click in it to focus it) and opening a chat from the list replaces the
  chat in that tile, so there is nothing to assign by hand. Opening a chat that is already on
  screen only focuses it. Each tile keeps its own draft; the grid, its chats and the focused
  tile are remembered between runs.
- Voice input: a speak key beside send in the composer records from the microphone and writes what you said into the message. Whisper runs on this machine (tiny, base or small, English, downloaded the first time) or on any server with an OpenAI style `/v1/audio/transcriptions`, chosen in settings.
- The `native` agent can search the web with `web_search` and read a page with `web_fetch`, which
  turns HTML into markdown, reads long pages in pieces, and downloads any file with `save_to`.
  Pass `prompt` to get the title model's answer to a request about the page, such as a summary or
  one fact, instead of the page.
- More tools for the `native` agent:
  - `bash` takes `background`, with `bash_output` and `bash_kill`, to run a dev server, watcher or long build while it carries on.
  - `start_session`, `send_message` and `wait_for_session` let one agent hand an issue or prompt to another session, steer it and wait for the result. `session_status` is the cheap check.
  - `start_session` can start in another project (`list_projects`) after the user allows it in the chat: once, always for that project, or always for any project. `DELETE /api/settings/cross-project` takes the standing permissions back.
  - `get_issue` reads an issue with its comments, and `file_issue` and `update_issue` take labels, priority and state.
  - `list_worktrees` and `create_worktree`, `todo_write` (drawn as a checklist in the chat), `screenshot` (headless Chrome, Chromium or Edge), `notify_user`, and `remember` / `recall` for per-project notes that open every later session.

- A status line under each chat's header: the server and model the agent is using, how full its
  context is against the model's window (amber from 60%, red from 80%), and how much of the input
  the prompt cache served. Each agent reports what it can: `claude` and `pi` name their model, `pi`
  its provider, `claude` and `codex` the window, and the `native` agent its server and model,
  following `/model` and `switch_model` as they change.
- Auto-compact for the `native` agent: once a chat's context passes **compact at** (80% by
  default, 0 to turn it off) agentbench summarises it and starts the agent afresh from the summary,
  as `/compact` does. The window is whatever the model's server reports (`/models`, llama.cpp's
  `/props`, Ollama's `/api/show`), or 128k when it does not say; there is no setting for it.
  `pi`, `claude` and `codex` compact themselves.

- Pair a phone: settings has a **pair a phone** section. Give it the address a phone reaches the
  server at and it shows a QR code holding `agentbench://pair?url=…&token=…`. Opening that link in
  the Android app connects it, and pasting one into the address field fills in the address and
  token.
- On a narrow window (a phone) the project list is a drawer behind a hamburger, the header
  stacks onto three rows, dialogs fit the screen, and the app keeps clear of the status and
  gesture bars.

- The main tabs read **agents** and **issues**, not the open chat's title.

- Android notifications: a chat that **needs you** or **failed**, and one that **finished**, raise a
  notification even with the app closed. A small foreground service holds one long poll open to the
  server (a request every 25 seconds, answered at once when something changes), backs off while the
  server is away, and restarts after a reboot; a 15 minute job looks as well when the system stops
  the service. Turn it off with settings → general → chats → alerts. The Android build is now
  `packaging/android/build.sh`, which adds the Kotlin service (compiled with kotlinc, no Gradle).
- Android: tapping a notification opens the chat it is about.
- Android: a launcher icon.

### Fixed

- Android: the app kept nothing between launches, so the paired server was forgotten. Its settings are now saved in the app's private files.
- A long draft scrolls inside the composer instead of growing it until the send, speak and attach keys are pushed out of the window.
- A long speech model name no longer pushes the dropdown and its help icon out of the settings dialog.
- Pasting or attaching a picture no longer takes the cursor out of the composer.
- A worktree that was deleted from disk no longer keeps its **gone** marker after you delete its
  last chat. The marker stays only while a chat there still needs reading.

## [0.1.1] - 2026-10-23

### Changed
- The icon is a face in a hard hat.

## [0.1.0] - 2026-10-22

First release.

### Added
- The `agentbench` window and server in one binary, and `agentbench-server` for headless machines.
- Projects, worktrees, agent chats and an issue tracker kept in one SQLite file.
- `.deb`, `.msi` and `.dmg` installers and `.tar.gz` / `.zip` archives with the Agentbench icon.
