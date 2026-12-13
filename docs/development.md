# Development checks

## Liveness and lock order

The autopilot state deadlock (`state_for` held `runner.pressure` while placing code took it again) hung every GUI poll. Four layers now guard that class.

| Layer | Where | What it proves |
|---|---|---|
| Liveness harness | `crates/server/src/liveness.rs` | A runner with a rich store (every automation level, issue state, session status, pressure state, an online, an offline and a revoked node, an issue waiting for nvidia-smi, android and fonts, a missing target dir) answers every GUI read within 10 seconds, each on its own thread. Eight threads then repeat the whole set 50 times while a ninth keeps feeding pressure samples. A hang fails with the name of the call. |
| Lock order scan | `crates/server/src/lock_order.rs` | No function holds a `pressure.lock()` guard while calling a function that takes the pressure lock, directly or through other functions. A name based scan, with tests that the scan flags the old `state_for` and accepts the fixed one. |
| Real server smoke test | `crates/server/tests/server_smoke.rs` | The built binary on a fresh temp home and a free port answers the GUI and terminal reads in 3 seconds each, with an issue waiting for a capability seeded through the API. It refuses to run on port 7420 or a port in use. Unix only for now. |
| Install checks | `scripts/install-check.sh`, `scripts/post-install-check.sh` | See below. |

The scan is name based because `loom` and the `parking_lot` deadlock detector are not dependencies, and the runner uses std mutexes everywhere. The liveness harness catches what a name scan cannot (a cycle through a closure or a trait call), and the scan catches it without needing a trigger state.

Lock order of the runner mutexes: `pressure` is a leaf. Nothing else may be taken, and no call that does I/O or locks again, while its guard is held. Copy what is needed out of the guard and drop it first. The node table (`links.inner`), the lsp pool and the store handle are also leaves: take one, copy, release.

## Pressure lock audit

Every `runner.pressure.lock()` site in `autopilot.rs`, `placing.rs`:

| Site | Holds the guard over | Verdict |
|---|---|---|
| `state_for` | `monitor.current` only, after nodes, waiting and disk reads | fixed in cfd41ae, and `pressure::enabled(store)` (a store read) now runs before the lock |
| `observe_pressure` disable branch | `state`, `is_empty`, `disable`, then drop before the log | ok |
| `observe_pressure` observe block | `observe`, flag updates, in its own block | ok |
| `observe_pressure` strained check | `state()` in one expression | ok |
| `pressure_areas` | `current` in one expression | ok |
| `pause_and_resume_hosts` | `state`, `pause_notice` in a block, then the leftover note after | ok |
| `pause_for_pressure` insert | `messaged.insert` in one expression, then `tell` after the guard is gone | ok |
| `resume_after_pressure` (two blocks) | copy ids, then remove ids, then store reads and `tell` after | ok |
| `resume_one_after_pressure` | `messaged.remove` in one expression | ok |
| `effective_cap` | `cap` in one expression | ok |
| `paused_by_pressure` (three sites) | one expression each, `last_reply` and `resume_one_after_pressure` run between them | ok |
| `spawn` culprits | `set_culprits` in one expression, after the slow attribution sample | ok |
| `placing::candidates` | state copy in a block; `pressure::enabled(store)` moved out of the guard | fixed |

## Installing a server build

Before replacing the installed binary:

```
scripts/install-check.sh /path/to/new/agentbench-server
```

It starts the new binary on a fresh store and then on a `sqlite3 .backup` copy of the live store, each on a spare port, asks the same endpoints the apps poll with a 3 second limit, and compares the API version with the running server when `AGENTBENCH_URL` and `AGENTBENCH_TOKEN` are set. It prints OK or the failing endpoint and exits non zero. It never touches the live store, the live port or the running server.

A server records the path of its store the first time it starts. A server started on a store whose recorded path is somewhere else (a `sqlite3 .backup` copy, a copied folder) is a copy of the store: it resumes no turn, starts no agent, and runs no autopilot, judge, GitHub poller or worker, and the overview says `agents_disabled` so the apps show a banner. A store with sessions and no recorded path in a folder other than the default home is a copy too. The check also sets `AGENTBENCH_NO_RESUME=1` (or pass `--no-agents`) so even the fresh store runs no agent. To promote a copy on purpose, start it once with `AGENTBENCH_ADOPT_STORE=1`.

After the restart:

```
scripts/post-install-check.sh <tag>
```

It asks the real server for the same endpoints with a 3 second limit and exits non zero on a timeout or any status other than 200. On failure it prints the rollback: copy `agentbench-server.bak-pre-<tag>` back over the binary, then restart. A failure means roll back at once, then investigate.

It then runs `scripts/gate-check.sh`, which reads the pressure block of `/api/autopilot` and fails when every measure is under its line but the effective cap is below the configured cap.

## Renamed project folders

Sync revives a missing worktree record when its old path resolves again (for example a symlink to the new place) to a tree git lists: sessions move to the live record and the dead one is dropped. A project path that still exists but resolves to the main tree under another name is updated the same way. When sync cannot decide, run `agentbench projects set-path <project> <folder>`; the folder must be a git repo inside the home folder, and the project and its main worktree record move together.

## Git spawn budget

The server must not run git inside a request handler, and idle timers must not respawn git for a repo that has not changed. `crates/server/src/spawn_budget.rs` builds 4 repos with 40 worktrees and counts every spawn through `git::spawn_counts` (also served at `GET /api/debug/spawns`, grouped by subcommand and directory). It asserts:

- the overview, sessions, autopilot, projects and issues reads spawn 0 git processes;
- a cold pass spawns at most one process per worktree plus two per repo;
- four more timer passes with nothing changed spawn 0;
- touching one worktree index costs exactly one `status` respawn.

Basis for the numbers: on the live server (strace, 8 s, 9 workers, 41 worktrees) 155 git spawns were seen, 114 of them `worktree list --porcelain`, about 19 a second; each also searched 9 PATH entries. The same fixture before the cache measured 21 `worktree list` spawns per repo and 40 `status` plus 40 `merge-base` spawns over 4 timer passes. The git binary is now resolved once (`AGENTBENCH_GIT` overrides it) and read only probes run with `--no-optional-locks`. Cache keys are the HEAD, index, packed-refs and ref file stamps.

The 1 second bound on each GUI read in the same file comes from the issue, not from a measurement.

The open messages read of a session now starts after `reply_cutoff` instead of reading every row. On a `sqlite3 .backup` copy of the live store, the supervisor session has 16651 rows (43 MB of entries): reading all of them took 33 ms in sqlite alone, the rows after the cutoff (2273, 6 MB) took 7 ms; the server also decodes and scans every row in Rust on each call, which is the larger part of the cost.

## Load gate fixtures

The worker gate is decided by one pure function, `admission::admission`, and nothing else. Its cases live in `crates/server/tests/admission_table.rs`. Whenever a real reading blocks work, save it as JSON under `crates/server/tests/fixtures/pressure/` and add it to `crates/server/tests/platform_readers.rs`, so that reading can never block work again.

## Turn states and the turn lease

One session has at most one turn. The states of a turn, in `crates/server/src/runner.rs`:

| State | Meaning |
|---|---|
| running | `Runner::live` holds the session and a `drive` task runs the agent. The session status is running. |
| parked at a tool boundary | The agent returned with `Event::Parked` while the server drains (or the node was lost). The session id is in `parked` (or `node_parked`) and the status stays running. `drain` saves the ids under `restart_parked`. |
| interrupted | The turn outlived the drain limit. `drain` cancels it, writes a notice and saves the id under `restart_interrupted`. |
| resumed | After the restart `lib.rs` calls `reset_running` (status becomes stopped) and then `Runner::resume`: a parked turn carries on with an empty message, an interrupted or cut one gets the restart note. |

Findings that caused a second copy of a turn:

- `resume` could run twice for the same session, once with the sessions that `reset_running` returned and once through `restart_interrupted`, and a second call steered the restart note into the running turn as another message.
- `tell` (the autopilot nudge, the judge follow up and the rest) starts a turn when none is live. Between `resume` and the resumed turn being registered, a nudge started its own turn first.
- Nothing recorded who owned a turn, so a second server process on the same store (the old one still draining while the new one starts) could start the same session again.

What holds now:

- `turn_leases` table (session, epoch, holder, taken_at). `dispatch` and `fold_idle` take the lease through `Runner::begin_turn` before they register the turn. The holder is `<pid>:<random>` of this server. A lease held by another live process refuses the start, writes a warning on the session and an autopilot log line `refused a second turn`. A lease of a dead process or of this server is taken over with epoch plus one. `drive` releases its epoch when the turn ends.
- `Runner::resume` claims each session once per server run (`claim_resume`) and skips a session that already has a live turn.
- While a resume is pending, a message from the system (`from` is not `server`) goes to the deferred queue and is delivered after the resume ends, so a nudge or judge follow up waits behind the resumed turn.

Tests are in `crates/server/src/runner/lease.rs`: resume twice, resume with the old turn still running, a lease held by another process, takeover of a dead lease, and a nudge during a pending resume.
