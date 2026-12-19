# Agent rules

## The API is additive only

The app and the server are installed separately, so an old app talks to a new server and the other way round.

- New response fields get `#[serde(default)]`. New request fields are optional.
- Never rename or remove a field or an enum variant, and never change a field's type.
- Enums the app decodes keep a `#[serde(other)] Unknown` variant.
- A new endpoint may be missing on an older server. The app treats a 404 on a read as "not supported", not as an error.
- Record the new shape: run `RECORD_API_FIXTURES=1 cargo test -p agentbench-server --lib the_recorded_api_fixtures` after bumping `API_VERSION`, which writes `crates/core/tests/fixtures/api/v<N>/`. Keep every older version's fixtures.
- `crates/core/tests/compat.rs` decodes every recorded fixture with today's types and fails on any removed, renamed or retyped field. The failure message points back here.
- `fixtures/api/v<N>/schema.json` records the field and type shape of every response; today's serialised types must keep it. `RECORD_API_FIXTURES=1 cargo test -p agentbench-core --test compat` rewrites it.
- A new endpoint or feature gets a capability constant (like `API_ISSUE_DEPS`) in core, `API_VERSION` rises to it, and the app hides the feature when the server's `api_version` is lower.
- A break that cannot be avoided bumps `API_VERSION` and `MIN_CLIENT_API` in `crates/core/src/lib.rs` on purpose, and the PR says so. The app then shows an out-of-date banner for that workspace.

## Installing a server build

Run `scripts/install-check.sh <new agentbench-server>` before replacing a binary and `scripts/post-install-check.sh <tag>` after the restart. A failure means roll back at once. Details in `docs/development.md`.

A server on a copy of the store (a backup in another folder) runs no agents by design; start test copies with `AGENTBENCH_NO_RESUME=1` as well.

## Workers

Build with a private `CARGO_TARGET_DIR` per issue. A shared one lets a stale `cargo install` hold the target-dir lock and every build waits blind.

Heavy suites run under `systemd-run --user --scope -p MemoryMax=<size>` inside the workers slice, which has one shared limit (`agentbench-server autopilot` prints it). Set `RUST_TEST_THREADS` to the slice's free bytes (`memory.max` minus `memory.current`) divided by the measured peak per test thread (the app sweep binary peaks at 1.66 GB for 8 threads, about 0.21 GB each), at most the CPU count. A tool result that says `killed by the kernel: the workers slice is out of memory` is a capacity limit: wait for other jobs to finish and lower the thread count, do not retry blind.

## Worktrees of another repo

A worktree for a repo you are not working in goes outside `~/git/.worktrees/` (for example `/mnt/data/supw/<repo>-<branch>`); the sweep only removes worktrees agentbench created.

## Answering a waiting_on_user question

Answer with `comment_on_issue` only: the autopilot resumes the idle worker with the answer, or starts a new one only when no live session is left, so do not also `send_message` to it.
