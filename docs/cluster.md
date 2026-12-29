# Cluster: one primary, worker nodes

The user asked, on 2 Dec, for "workspace workers (separate machines in the same workspace, same skills, same memory, same supervisor)" because one machine runs out of RAM, disk and CPU. This document settles the design and records a measured prototype. The work is split into slice issues, listed at the end.

## The decision

One **primary** keeps everything shared: the database, issues, the supervisor, autopilot, judging and merging, notes, skills, model keys and quota, and transcripts. A **node** is the same binary started as `agentbench-server worker --primary <link>`. It dials out to the primary over the pinned TLS channel, so it needs no inbound port and works behind NAT. It hosts checkouts and worktrees and **runs the tools of sessions placed on it**. The agent loop and every model call stay on the primary.

The recommendation in the issue holds, and the code backs it:

- In `crates/agent-native/src/native.rs`, `Native::run` is the loop. It calls `complete()` for the model and then goes through one `match name` per tool call, which falls through to `Native::tool`. Every tool that touches the machine is reached from those two places, and every one of them is a function of `(name, args, workspace root, session, stop token)` that returns `Result<String, String>`, plus picture parts for a few. That is a natural RPC boundary: no tool keeps a pointer into the loop's state.
- The rest of a turn (the request log, compaction, folding, retries, quota pacing, the secrets fill and scrub, the repeat guard, the guard rules check, `ask_user`, the tracker `Api`) never touches the worktree. It can stay on the primary unchanged.
- The primary's resident size is the loop, not the tools. On this desktop the server process holds 17.4 GB of anonymous memory with no language server or build running (`/proc/945637/smaps`, 2 Dec), while rust-analyzer peaks at 4.3 GB on average and 6.2 GB at most per worktree (43 starts in the journal over two days). Builds, language servers and browsers are what a node takes away, so they are what the seam must move. The primary's own size is a separate bug, filed as its own issue.

Three changes from the recommendation, each forced by something in the code:

1. **The seam is two layers, not one trait over everything.** File tools and `bash` are plain functions of the workspace, but language servers (`agent_core::code::Code`), background jobs (`agent_core::jobs::Jobs`), browsers (`browser::Browsers`) and MCP servers (`agent_core::mcp`) are long lived *pools* owned by `Native`. They must live on the node with the processes they hold, so the node runs whole services, not single calls. The trait is therefore `ToolHost` with a small number of coarse methods, and the remote implementation forwards each one to a node that owns its own `Jobs`, `Code`, `Browsers` and `Mcp`.
2. **The server token never reaches a node.** `Context::env()` puts `AGENTBENCH_URL` and the full `AGENTBENCH_TOKEN` in every command's environment today. On a node that would hand the whole primary to anything running there, which breaks the security goal. A node gets a **per session token**, scoped to the session's own project and the worker tool list, that dies with the session. This is slice 2 work and it also hardens the local case.
3. **Frames are one write each, and TCP_NODELAY is on.** The first prototype run wrote the length prefix and the body as two writes and measured 92 ms per round trip on loopback (Nagle and delayed ACK). One buffer per frame and `set_nodelay(true)` brought it to 11 to 17 microseconds. This is a rule of the protocol, with a test.

## 1. The tool host seam

The trait sits in `agent-native`, which owns the tool layer. `Native` holds an `Arc<dyn ToolHost>` per session, chosen by the runner when the session starts. `LocalHost` wraps today's code; `RemoteHost` speaks the wire protocol below. A session with no node uses `LocalHost`, which calls exactly the functions called today, so local behaviour stays byte identical: the agent-native tests pass unchanged, and slice 1 adds no other change.

```rust
pub struct Place {
    pub session: SessionId,
    pub root: PathBuf,
    pub env: Vec<(String, String)>,
}

pub struct Ran {
    pub text: String,
    pub parts: Vec<Value>,
}

pub enum Chunk {
    Out(String),
    Status(Vec<agentbench_core::Lsp>),
}

#[async_trait]
pub trait ToolHost: Send + Sync {
    fn node(&self) -> Option<&str>;

    async fn file(&self, at: &Place, tool: &str, args: &Value) -> Result<Ran, String>;

    async fn bash(
        &self,
        at: &Place,
        command: &str,
        timeout: Duration,
        limits: Limits,
        shell: Shell,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String>;

    async fn job_start(&self, at: &Place, command: &str, limits: Limits, shell: Shell) -> Result<String, String>;
    async fn job_output(&self, at: &Place, handle: Option<&str>, wait: Duration, until: Option<&str>, stop: &CancellationToken) -> Result<String, String>;
    async fn job_kill(&self, at: &Place, handle: &str) -> Result<String, String>;
    async fn jobs(&self, session: SessionId) -> Vec<agentbench_core::Job>;
    async fn end(&self, session: SessionId);

    async fn code(&self, at: &Place, tool: &str, args: &Value, out: &(dyn Fn(Chunk) + Send + Sync), stop: &CancellationToken) -> Result<String, String>;
    async fn after_edit(&self, at: &Place, edited: &[PathBuf], stop: &CancellationToken) -> Option<String>;
    async fn languages(&self, root: &Path) -> Vec<String>;

    async fn browser(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;
    async fn screenshot(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;
    async fn mcp(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;

    async fn prompt_files(&self, root: &Path) -> PromptFiles;
    async fn git(&self, root: &Path, args: &[String]) -> Result<String, String>;
}
```

`file` covers `list_files`, `read_file` (including pictures, sound and video through `media::read`, returned as `parts`), `write_file`, `save_file`, `edit_file`, `search_files`, `replace_in_files` and `load_skill`. Sound is transcribed on the primary: the node sends the samples and the primary's Whisper reads them, so no node needs a speech model. `prompt_files` returns what `system_in` reads from disk today (`AGENTS.md` in the worktree, the skills listing, the MCP section) so the system prompt is built on the primary from the node's files.

`web_search`, `web_fetch` and `find_skills` stay on the primary: they need no worktree, and keeping them there keeps one search budget. The tracker tools, `ask_user`, `request_secret`, `todo_write`, `switch_model` and `wait_for_session` stay on the primary because they are the loop.

The secrets fill happens before the call leaves the primary and the scrub after the answer returns, exactly where it is today (`self.secrets.fill` and `self.secrets.scrub` in `Native::run`). So a secret reaches a node only inside the one call that uses it, and is never stored there.

### Measured on a loopback worker

`crates/agent-native/examples/toolhost_loopback.rs` is the throwaway prototype. It runs a worker over TLS on 127.0.0.1, pinned with `agentbench_core::pin::client_config` against an rcgen certificate (the same code `tls.rs` and #1729 use). It speaks the frame protocol below and calls the real `Workspace` and `spawn::prepare_with` on both sides. Run it with `STREAM_SECS=300 cargo run --release -p agent-native --example toolhost_loopback`. These are the numbers from the 300 second run on this desktop, under memory pressure (37 GB of swap in use):

| Measure | Local | Through the worker |
|---|---|---|
| Connect, TLS handshake and version hello | | 0.54 ms |
| Wrong pin | | refused, the error names both fingerprints |
| Ping round trip, 1000 calls | | p50 10.6 us, p95 15.1 us |
| `read_file` 1 KB, 300 calls | p50 8.5 us | p50 22.1 us, 76 bytes up, 1051 down |
| `read_file` one 50 KB page, 100 calls | p50 53 us | p50 157 us, 74 bytes up, 51,179 down |
| `bash true`, 50 calls | p50 432 us | p50 449 us |
| write, edit, a refused edit, read | | answers and files byte identical to local; 427 bytes up, 370 down |
| 512 KB picture | 0.17 ms | 1.08 ms, 1.33x on the wire (base64) |
| 5 MB file | 1.4 ms | 8.6 ms, 613 MB/s |
| 24 MB, the whole request budget | 6.6 ms | 35 ms, 713 MB/s |
| Cancel a command with two background children | | answered 1.1 ms after the cancel, no process left in its group |
| 5 minute build printing 10 lines a second | | 3000 of 3000 lines, 413 KB down, 35 KB up; line print to primary p50 209 us, p95 324 us, max 8.3 ms |
| Ping while that build streamed, 1217 pings | | p50 42 us, p95 110 us |

What the numbers mean for the design:

- **Latency is not the cost.** The seam adds about 12 to 100 microseconds per call on loopback. An ICMP round trip to a second machine on this LAN (10.100.2.73) is 0.28 ms, so a remote call costs about 0.3 to 0.5 ms more than a local one. A model step takes seconds. A turn of 200 tool calls gains well under a tenth of a second.
- **Streaming works on one connection.** Long output arrives as `chunk` frames within a third of a millisecond, and other calls (pings here) stay fast while it streams. One multiplexed connection per node is enough; no second channel is needed.
- **Big payloads fit.** The 24 MB request budget (`default_request_budget`) crosses in 35 ms. Pictures are already capped at 512 KB (`media::IMAGE_MAX`). Base64 costs a third more bytes; slice 3 sends raw bytes in a binary frame instead, since the frame is length prefixed.
- **Cancel is clean.** The node kills the process group on a `cancel` frame, as `bash()` does today with `signal_group(pid, "-KILL")`.

The prototype does not run through `Native` and has no reconnect, pairing or per session token. Those are slices 1 to 3, and their tests repeat these measurements against the real trait.

### Measured through the real trait

Slice 3 repeats the table with `RemoteHost` and the node service (`crates/agent-native/src/remote.rs`), run as `STREAM_SECS=300 cargo run --release -p agent-native --example toolhost_remote`. The example joins the two ends with an in process channel, so it measures the trait, the frame types, the node's own `Jobs` and the `LocalHost` code, and leaves out TLS and the socket (those are measured above, and the server tests cover them). Numbers from the 300 second run on this desktop:

| Measure | Local | Through the node |
|---|---|---|
| Ping round trip, 1000 calls | | p50 9.0 us, p95 9.9 us |
| `read_file` 1 KB, 300 calls | p50 15.6 us | p50 24.8 us |
| `read_file` one 50 KB page, 100 calls | p50 53.0 us | p50 59.4 us |
| `bash true`, 50 calls | p50 528 us | p50 536 us |
| write, edit, a refused edit, read | | answers and files byte identical to local |
| 512 KB write | 0.34 ms | 0.59 ms |
| 5 MB write | 3.1 ms | 6.2 ms, 846 MB/s |
| 24 MB write, the whole request budget | 17.1 ms | 31.7 ms, 794 MB/s, byte identical |
| Cancel a command with two background children | | stopped 1.0 ms after the cancel, no process left in its group |
| 5 minute build printing 10 lines a second | | 3000 of 3000 lines, in order; print to primary p50 158 us, p95 216 us, max 2.3 ms |
| Ping while that build streamed, 1218 pings | | p50 4.5 us, p95 8.3 us, max 18.7 us |

What slice 3 settled on the wire:

- `call` carries `session`, `root`, `tool`, `args`, `env` and `deadline_ms`. Output of `bash` goes back as `chunk` frames whose byte tail is the raw output; `done` carries `ok`, `text` and `parts`, and `text` is exactly what local `bash()` returns, because the node runs the same `bash_stream` code, cgroup scope and memory messages.
- Pictures and sound from `read_file` leave the node with their base64 stripped from `parts` and `spans` listing each one's length; the bytes ride after the header and the primary puts the encoding back. A `write_file` body travels as the byte tail too. Sound for Whisper is a `samples` call that returns 32 bit float samples as the tail, so `Ears` stays on the primary.
- `cancel` cancels the node's token for that `id`, which runs the same group kill as a local stop.
- Background jobs live in the node's own `Jobs`. The node sends a `job_event` whenever a job's output or state changes, and `RemoteHost::jobs` answers from that cache, so the job list in the window needs no round trip.
- The runner routes by the worktree's node (`worktree_nodes`, `Store::place_worktree`): `Native::place` asks the router for the session's root and uses `RemoteHost` when a node holds it, `LocalHost` otherwise. A pinned node that is offline is an error for that turn.

## Wire protocol

The node dials the primary's existing HTTPS listener and upgrades `GET /api/nodes/link` to a WebSocket (`tokio-tungstenite` is already a dependency), so no new port is opened. TLS is the server's own certificate from #1729, pinned by the fingerprint in the pairing link. Each WebSocket binary message is one frame: a JSON header, and for bulk data a raw byte tail after a length prefix. Every frame goes out as a single write, with TCP_NODELAY on both ends.

A link message may carry up to 256 MiB. The skills and bin mirror goes as one `sync` message and was 34 MB on the first real pairing, which the old 16 MiB limit refused.

Either side may start a request; `id` is unique per direction. Messages:

| Message | Direction | Fields |
|---|---|---|
| `hello` | node to primary | `node_id`, `token`, `version`, `api_version`, `os`, `arch`, `capacity` |
| `welcome` / `refused` | primary to node | `primary_version` / `reason` (version mismatch, revoked, unknown) |
| `readings` | node to primary, every 10 s (`pressure::SAMPLE_EVERY`) | `PressureReadings` as today, plus `disks_free`, `gpus`, `sessions` |
| `ping` / `pong` | both | `id` |
| `call` | primary to node | `id`, `session`, `root`, `tool`, `args`, `env`, `deadline_ms` |
| `chunk` | node to primary | `id`, `kind` (`out`, `lsp`), `data` or byte tail |
| `done` | node to primary | `id`, `ok`, `text`, `parts` |
| `cancel` | primary to node | `id` |
| `job_event` | node to primary | `session`, `handle`, `exit` |
| `git` | primary to node | `id`, `root`, `args`, or `fetch` to stream a pack back |
| `sync` | primary to node | `kind` (`skills`, `bin`, `agents_md`), `version`, byte tail |
| `drain` | primary to node | take no new sessions |
| `inventory` | node to primary, after reconnect | running calls and jobs by `id` and session, worktrees with heads |
| `bye` | both | `reason` |
| `proxy` | node to primary | `id`, `session`, `name`, `args`, `cwd`, stdin as the byte tail |
| `proxy_done` | primary to node | `id`, `exit`, `err`, stdout as the byte tail |

## 2. Code and worktrees

- **Getting a project.** The node clones from the project's remote (`git::remote_url`) when it has one and can reach it. For a project with no remote, or one whose default branch has commits not in the remote, the primary serves a `git bundle` of the default branch over a `git` frame. A bundle of this repository's `master` is 4.9 MB. The node keeps one clone per project under `<node home>/git/<project>` and makes worktrees beside it with today's `git::add_worktree` naming.
- **Work coming back.** Workers commit on their branch, as now. When the judge asks, the primary runs `git fetch` from the node over a `git` frame (the node streams a pack of `refs/heads/<branch>`) into the primary's checkout, so the existing judge, review and `merge_branch` flow and the protected branch rules work unchanged on the primary. Workers still never push; the node never pushes either. Projects with a shared remote may later push from the node, but that is not needed for the first version.
- **Keeping the node's default branch current.** Only the primary commits to the default branch, so the node's copy never diverges from it. Before every `git worktree add`, and before every turn of a node session (placement, resume after a node returns, each message that starts a turn), `node_git::refresh_default` compares the node's `refs/heads/<default>` with the primary's. When they differ the primary sends a bundle of its default branch (only the commits after the node's head when that head is an ancestor) as the byte tail of a `git fetch` frame, fetched into `refs/agentbench/primary` on the node clone, and the node's default branch is then moved to it with `git branch -f`, or with `merge --ff-only` when the clone has it checked out. Another session's branch is never touched. If the node's default branch is not an ancestor of the primary's, a full bundle is sent and the branch is reset to the primary's (the primary is the truth); a clone with the default branch checked out refuses and reports it instead of rewriting a work tree. After a refresh `git merge <default>` inside any node worktree sees the primary's current commits, and the session gets a notice saying so. A node that is offline refuses the placement with `node <name> lost`. The system prompt of a node session carries a `node_main` section saying this.
- **Behind main check.** Before the autopilot pulls a node branch back, it counts the primary's default branch commits missing from the branch and logs `<branch> is behind <default> by N commits` in the feed, so the merge conflict is explained before it happens.
- **Reads of the worktree.** `git status`, the diff stat and the dirty file list the supervisor uses (`git::diff_stat`, `dirty_files`, `status_entries`, `commits_ahead`) run on the node through `ToolHost::git`, so the supervisor sees uncommitted work too. `git.rs` already funnels everything through `command(dir, sign)`; slice 4 routes it by the worktree's node.
- **One owner per worktree.** A worktree row gets `node` (empty for the primary). A session is pinned to the node of its worktree and never moves while running.

## 3. Shared files an agent expects

| Thing | Where it lives | How a node gets it |
|---|---|---|
| Notes, global notes, vision, issues | primary database | never copied; the system prompt is built on the primary |
| Skills (`~/.agents/skills`) | primary | mirrored read only, version stamped (content hash), refreshed on change; a node never edits them |
| `~/.agents/bin` (`gpu-run`, `hsway`) | primary | mirrored read only, version stamped, put first on the node's `PATH`; the mirror also gets one shim per proxied command and `agent-memory`, added at sync time |
| `~/.agents/AGENTS.md` (user instructions) | primary | read on the primary into the prompt; not copied |
| The memory index files | primary | a node session reads them with `agent-memory <file>` (no file lists them), which asks the primary to read `~/.agents/memory/<file>` read only with the secret scrub applied; credential files are never served |
| MCP servers config | per project, in the repo | comes with the checkout; the MCP processes run on the node |
| Language servers | node | the node's own installs, reported in `hello` capacity; a missing one shows as Missing as today |
| GPU locks `/tmp/gpu<N>.lock` | node | per machine by nature; `gpu-run` on the node takes the node's locks |
| Scratch, cargo target dirs | node | per node; the per issue target dir and its cleanup (#1549) run on the node |
| Secrets | primary | filled into the one call, scrubbed from its output, never stored on a node |

The standing rules keep holding because they are enforced where they are today: the guard rules and the brief are checked and built on the primary for every call; `gpu-run` is the same script, mirrored; the node's own `hello` lists its GPUs, and a node with no GPU label is never given a `needs gpu` issue. The rule "never the Spark" is a node exclusion list in settings, checked at placement. Private project names stay out of public repos because the commits are made in the same worktrees by the same agent with the same brief.

The mirror, as built in slice 6: while a node is linked and not excluded, the primary packs `~/.agents/skills` and `~/.agents/bin` every 30 s (files in `.gitignore`, `secrets`, `.git`, `.env*`, `*.pem`, `*.key` and ssh key names are skipped) and takes the SHA-256 of the archive as the version. It sends a `sync` frame (kind, version, archive as the byte tail) only when the node's held version differs; the node answers `synced`, unpacks into `<node home>/agents/<kind>`, marks the files read only and swaps the folder in one rename. A node reports what it holds in `hello` (`capacity.held`) and its GPU names in `capacity.gpus`, empty when it has none. Commands on a node get `<node home>/agents/bin` first on `PATH`, and `skillset::roots` reads `<node home>/agents/skills`. The setting `node_exclude` (comma or newline separated node names) stops the mirror to those nodes. It is unset by default, so every linked node gets the mirror. A symlink in either folder is followed, but one whose real path has a secret named part or lies under `~/.agents/secrets` is skipped and logged.

The `docker` shim first runs the node's own docker (through `sg docker` when the process predates the group membership) and proxies only when the node has none it can use. The command proxy: the node has no logins, so `gh`, `ssh`, `scp`, `kubectl`, `docker`, `helm` and `virsh` are shims in `<node home>/agents/bin`, written at sync time from the setting `node_proxy_commands` (comma or newline separated, default exactly those seven; there is no `git push` shim, workers never push). Each shim runs `agentbench-server node-proxy <name> <args>`, which sends the arguments, its stdin (capped at 1 MiB) and the working directory to the node service over a unix socket at `<node home>/proxy.sock` (mode 600), which forwards them as a `proxy` frame. Before it leaves the node, a call whose arguments name a file that exists only on the node (under the worktree or the working directory) is refused with the reason, because the primary cannot see it; the agent is told to bring file content through a tool call. On the primary the session must be live and placed on the node that asked, the command must be on the allowlist, and the command line goes through the same guard rules as a local `bash` call. Mutating `kubectl`, `docker`, `helm` and `virsh` verbs also need the project to allow the deploy risky action. The command then runs as the primary's user with the primary's logins in a scratch directory (`<tmp>/agentbench-proxy/<session>`), never another session's worktree, with a 900 second limit (the longest a foreground command may run), stdout and stderr capped at 16 MiB each (past that the start and the end are kept, with a truncation note), and the secret scrub applied. Each call is logged in the session transcript as a notice naming the node and the exit code, and counted in the setting `node_proxy_calls:<node id>`. `PATH` for these commands can be extended with `node_proxy_path`.

The proxy runs programs on the primary with its logins, so arguments are vetted by an allowlist (`crates/server/src/proxy_policy.rs`) after the guard rules, and anything not listed is refused with the reason, never guessed at.

- **ssh**: `ssh host <command>` reaches every host the primary's key reaches, which is the same trust as the primary's own bash. The proxy never edits `~/.ssh/config` or the known hosts file (`UserKnownHostsFile`, `-F` and `-i` are refused). Remove `ssh` and `scp` from the setting `node_proxy_commands` to turn them off for nodes, and any other command the same way. Options: `-p`, `-l`, `-4`, `-6`, `-q`, `-T`, `-n`, and `-o` only for `StrictHostKeyChecking`, `ConnectTimeout` and `BatchMode`, in any spelling or case (`-oX=y`, `-o x=y`, `-vvo...`). Refused: `-F`, `-S`, `-E`, `-i`, `-J`, `-W`, `-w`, `-L`, `-R`, `-D`, `-v`, every other `-o` (`ProxyCommand`, `LocalCommand`, `Include`, `UserKnownHostsFile`). The remote command is passed as one argument.
- **scp**: `-P`, `-4`, `-6`, `-q`, `-r`, `-p`, and exactly one remote side and one plain file name in the proxy scratch directory. Refused: `-S`, `-F`, `-i`, `-J`, `-o`, remote to remote copies, any path.
- **gh**: `search`, `status`, `api`, plus `pr view|list|diff|checks|status`, `issue view|list|status`, `run view|list`, `workflow view|list`, `release view|list`, `repo view|list`, `label list` and `auth status` (no options, so no `--show-token`). Refused: `alias`, `extension`, `config`, `codespace`, `ssh-key`, `gpg-key`, `secret`, `variable`, `auth token|login|refresh`, `workflow run`, `repo delete`, `release delete`, every `pr`, `issue` and `label` write (create, merge, comment, review, edit, close, ready; GitHub writes go through the outbox with `github_post`, never the proxy), any `api` method other than GET, any `api` field or `--input`, `--body-file`, `--notes-file`, `--config`, `--hostname`.
- **kubectl**: read verbs `get describe logs top version api-resources explain cluster-info config` (`config` only `current-context`, `view`, `get-contexts`; no `--raw` or `--flatten`). Global flags with a value (`-n`, `--context`, `--cluster`, `-o`, `-l`, and a few more) are skipped before the verb is read, so they cannot hide it. Refused: `--kubeconfig`, `--server`, `--token`, `--as`, certificate flags, `-f`, `-k`, anything touching `secrets`, `-o` formats that read files, unknown flags and unknown verbs (a plugin would run `kubectl-<name>` on the primary).
- **docker**: read verbs `ps images logs inspect version info stats top`. Refused before the verb: every flag (`-H`, `--host`, `--context`, `--config`, `--tls*`). Other known verbs (`run`, `exec`, `rm`, `compose` and so on) follow the deploy risky action rule; unknown verbs are refused.
- **helm**: read verbs `list status get history version show search` and `repo list`. Refused: `--kubeconfig`, `--kube-apiserver` and the other connection flags, `-f`, `--values`, `--post-renderer`. `install`, `upgrade`, `uninstall`, `rollback`, `delete` follow the deploy risky action rule.
- **virsh**: read verbs `list dominfo domstate dumpxml domifaddr version nodeinfo`, always run with `--readonly`. Refused: `-c` and `--connect`, `-e`, `-d`, `-l`, `-k`. `destroy`, `start`, `qemu-agent-command` and the like follow the deploy risky action rule.

A mutating verb that passes the policy still needs the project to allow the deploy risky action, and is refused otherwise. Output of every proxied command, stdout and stderr, goes through the secret scrub (GitHub tokens, JWTs, bearer values, private key blocks, labelled passwords and long mixed case strings). The system prompt of a node session carries a `worker_node` section: the node's name, that files and builds are there, that the proxied commands see the primary's files and logins, that no logins exist on the node, and that a proxy limit must be reported in the reply.

## 4. Placement and scheduling

- Each node sends the same `PressureReadings` the local monitor builds in `host.rs` (PSI memory and io, `MemAvailable`, swap, load per core, disks), plus free bytes per path holding its checkouts and GPU memory. The primary keeps one `pressure::Monitor` per node, so a node's state (ok, pressure, critical) comes from the same code and the same history based stall lines as the primary's, with no new thresholds.
- A node takes a new worker only when its monitor is not in pressure or critical and its `MemAvailable` is above the largest worker's resident size it has seen (`Monitor::largest_worker`, measured on that node). The primary is a candidate under the same rule.
- Among candidates, the one with the most `MemAvailable` beyond its own largest worker wins. Ties go to the node already holding a clone of the project.
- Caps: the existing global and per project caps stay; each node adds its own cap, by default `pressure_cap` of its cores like the primary.
- `needs` labels on an issue or project (`gpu`, `mac`, `windows`, `node:<name>`) restrict candidates. A pinned node that is offline is an error on the issue, never a silent fallback.
- The disk sweep and target dir cleanup run on each node over `call` frames, and report freed bytes to the primary's feed.

As built in slice 7: `Links` keeps one `pressure::Monitor` per node, fed by its `readings` frames with the primary's `Limits`, and `placement.rs` holds the pure choice (`place`) over `Candidate` rows built in `placing.rs`. The per node cap is the setting `autopilot_node_cap`, default the global cap, scaled by the node's monitor like the primary's. `needs:gpu`, `needs:mac`, `needs:windows` and `node:<name>` (with or without the `needs:` prefix) on an issue label or a project tag restrict candidates; mac and windows follow the node's reported OS, gpu follows its reported GPU names. An unlinked, offline or drained pinned node leaves the issue in todo with a comment and a feed line. The sweep runs on a node as a `git` frame with `@sweep <stale ms> <dir names>` rooted at `<node home>/cargo-target`; the node deletes only stale, unused, named directories inside its home and the primary logs each as `node <name>: deleted build dir ...`. `GET /api/overview` carries `host.nodes` and `autopilot.nodes` (name, online, state, reason, available memory, largest worker, workers, cap), and `agentbench autopilot` prints them. Capability constant `API_NODE_PLACEMENT` is 25.

### What a node needs to take a job

Every node reports `caps` in its hello and on every readings frame, and the primary probes itself the same way (`crates/server/src/probe.rs`, each probe read only and tested against a fake root). Caps: `gpu` (a card under `/proc/driver/nvidia/gpus`), `gpu_run` (`~/.agents/bin/gpu-run`), `cuda_tools` (nvcc and ncu), `android` (an SDK with an emulator binary), `mac_ssh` and `win_ssh` (the host alias exists and a one second ssh probe connects, cached for 10 minutes), `data_disk` (`/mnt/data` mounted and writable), `core_disk` (`/core` mounted), `fonts` (a Latin sans font, the egui test harness panics without), `display_tools` (sway and grim), `gh_auth`, and `ram_gb:<n>`.

The needs of an issue come from `crates/server/src/needs.rs`: a table of plain keyword rules over the title, body and labels (no model call), plus the project setting. Examples: `gpu-run`, `CUDA`, `GPU1`, `waiting-gpu` need `gpu` and `gpu_run`; `ncu`, `nsys` add `cuda_tools`; `emulator`, `adb`, `APK` need `android`; `ssh mac`, `aarch64-apple`, `Metal` need `mac_ssh`; `ssh win` needs `win_ssh`; `/core`, `hf download` need `core_disk`; `/mnt/data`, `cargo-target` need `data_disk`; `screenshot`, `kittest`, `headless sway`, `lavapipe` need `fonts` and `display_tools`.

A host is eligible only when it has every needed cap and the other placement rules pass; otherwise the primary takes the job, and when no host has a cap the issue stays in todo with one feed line, `issue N needs gpu: no host has it`. `start_session` with a `node` goes through the same check and is refused with the reason unless `force` is true.

A node that reports no caps at all (an older binary, like the i9 before its update) is treated as lacking every cap, so it only gets jobs that need nothing. A probe that errors or panics reports its cap as missing, the whole probe has a two second deadline and falls back to the last good answer, and the ssh probes never run on the ping or hello path: a background thread refreshes them every 10 minutes and the probe only reads the cached result.

Keyword rules have two kinds of entry. A command (`gpu-run`, `ncu`, `adb`, `ssh mac`, `hf download`, `headless sway`) counts anywhere in the title and body. A plain word (`CUDA`, `emulator`, `kittest`, `/core`, `/mnt/data`) counts only in the title, the labels or a backtick span in the body, so a prose sentence that mentions the GPU does not pin an issue. A bare `/core` in prose never needs `core_disk`: it must be a backtick span on its own, or a path like `/core/models`. On inference-bench the project pin and the `perf` rule do not apply when the title or labels say docs, doc, ci or test and no GPU command is named. Over the last 60 issues this took the pinned count from 47 to 13.

Safety net: when a node session ends with a reply that says `no GPU`, `not installed`, `command not found` or similar for a tool the issue names, the autopilot skips the judge, stops the session, records the cap in the node's `caps_missing` (shown by `list_nodes` and the Nodes view), marks that issue and node as unplaceable and puts the issue back in todo, where it lands on another host. A compaction summary of the reply is never read this way: `<analysis>` and `<summary>` blocks and the summary preamble text are skipped, and `fonts` is only taken from a failed tool call or runtime error, never from words in the assistant's reply.

To add a cap, add a probe and its name to `ALL` in `probe.rs` with a test. To add a keyword, add it to a rule in `RULES` in `needs.rs` with a test. To pin a whole project: `agentbench-server projects set-needs <project> gpu,fonts` (an empty list clears the default pin; `inference-bench`, `tvbench`, `hwmedia` and `diagbench` are pinned to `gpu` unless the issue is docs only).

## 5. Failure

| Event | What happens |
|---|---|
| Node misses three `readings` (30 s) | its sessions show `node lost`; the running turn's pending call returns `node lost` to the loop, the loop parks the turn as a restart does today (`Event::Parked`, #1545); no new work is placed there |
| Node comes back | `hello` then `inventory`; calls still running on the node are reattached by `id` and their output is replayed from the node's buffer; jobs keep their handles; parked turns resume |
| Node gone for good | the user (or the supervisor, asked) marks it removed; its sessions end; their branches are re-run from the last commit the primary fetched, on another node |
| Primary restarts | nodes reconnect with backoff; a node keeps running calls and jobs for a grace window (the drain limit, `restart_drain_secs`), then kills them; turns park and resume as today |
| Two nodes for one worktree | refused: the worktree row has one `node`, and a node refuses a `call` for a root it does not hold |
| Link drops during a long build | the node keeps the process and buffers its output (jobs already keep a capped tail); reattach replays it |
| Version mismatch | `refused` with "node is 0.12.0, primary is 0.11.0; update the node" in the node's log and the Nodes view |

## 6. Security

- **Pairing** reuses the workspace pairing link from `crates/core/src/pairing.rs` with the `fp` field: `agentbench-server worker-link` on the primary prints `agentbench://pair?url=...&token=<one time node token>&fp=<sha256>&name=<node>`. The node stores the primary URL, the pinned fingerprint and a per node secret it receives on first connect. The one time token works once. `agentbench nodes link` takes `--url`, else uses the setting `node_link_url`, else the first non loopback address of the primary with the scheme it serves (https when TLS is on), and says on stderr which one it chose.
- **Per node token** authenticates the WebSocket. **Revoke** deletes it and closes the link; the node's sessions show `node revoked`. **Forget** (`agentbench nodes forget <node>`, `POST /api/nodes/{id}/forget`, API 28) then removes a revoked or offline node and its leftover worktree rows, and refuses while a live session runs on it.
- **Per session token**: commands on a node see an `AGENTBENCH_TOKEN` scoped to that session (its project, the worker tool list, no supervisor tools, no settings), valid while the session lives. This replaces the full server token in `Context::env()` for every session, local ones included.
- **What a compromised node can do:** run commands as its own user in its own worktrees, read the secrets filled into calls placed on it while it is compromised, and use the scoped session tokens of its own live sessions. It can also ask the primary to run the allowlisted proxy commands (by default `gh`, `ssh`, `scp`, `kubectl`, `docker`, `helm`, `virsh`) and to read memory notes, but only for its own live sessions, only past the guard rules and risky action rules, and with output scrubbed. Every such call is in that session's transcript with the node and exit code, and counted per node. It cannot read the primary's database, keys, other projects or other nodes, and no credential is ever copied to it.
- **What the primary can do to a node:** anything its user can. Pair a node only with a primary you control.

## 7. Install and operate

- `agentbench-server worker --primary <pairing link>` runs a node. It shares the binary and starts no supervisor, autopilot, triage, quota poll, speech or HTTP listener. Nothing else is installed by hand: the shims and `agent-memory` arrive with the `bin` mirror under `<node home>/agents/bin`, so nothing sits outside `.agents`, and no login, key or kubeconfig is set up on the node.
- The Docker image from #1522 runs a node with `command: worker`. A systemd user unit template and a Windows service and macOS LaunchAgent follow the server's existing units. Adding by SSH was dropped by the user on 22 Nov (#690), so the install step is: run the image or the binary, paste the link.
- A node on a different version than the primary is refused with a clear line. `hello` carries `version` and `api_version`; one more check in the version guard.
- A node whose build lacks a frame the primary uses is shown, not refused. `hello` carries `caps`, a list of what the build can do (`node-proxy`, `update`). A node without `node-proxy` shows `node i9 is on 0.11.0 without node-proxy, update it ...` in the REASON column of `agentbench nodes`, in `GET /api/nodes` (`outdated`, `caps`) and in the host list the autopilot reads. The autopilot does not place an issue on it when the title or body names a proxied command (`gh`, `ssh`, `scp`, `kubectl`, `docker`, `helm`, `virsh`, or the proxy allowlist setting) or a `Host` alias from the primary's `~/.ssh/config`. It places the issue on another host, or skips it with the same line, until the node is updated.
- `agentbench nodes update <node>` sends the primary's own binary down the pinned link in one `update` frame with its SHA-256. The node checks the hash, writes the file beside its own binary, renames it into place and exits with code 75 so its systemd user unit starts the new build. The primary refuses the update while the node has a live session or the link is down, when the node's os or arch differs from the primary's, and when the node is too old to take an `update` frame (that one needs a hand update once). `POST /api/nodes/{id}/update`, capability constant `API_NODE_UPDATE` is 28. The setting `node_update_binary` overrides which file the primary sends.
- `agentbench nodes` (list, link, drain, revoke), `GET /api/nodes`, `POST /api/nodes/link`, `POST /api/nodes/{id}/drain`, `DELETE /api/nodes/{id}`; `list_nodes` and a `node` argument on `start_session` and `file_issue` for the supervisor. All additive under `API_RULE`, with a capability constant.
- The window gets a Nodes view and a node badge on every session and worktree, designed from 2 or 3 mockups at desktop and phone width (390x844) first.

As built in slice 9: `agentbench nodes` prints a table (node, state, load per core, sessions, disk free, version, reason); `nodes link [--name]` prints a pairing link, `nodes drain <node>` and `nodes revoke <node>` take a name or id. `GET /api/nodes` adds `state`, `reason`, `sessions` and `disk_free` to each node. `Session.node` and `Worktree.node_name` carry the node name, empty on the primary. The supervisor tool `list_nodes` lists nodes, `start_session` takes `node` (places the worktree on that node, and fails with a clear message when it is unknown, offline, lost, drained or revoked), and `file_issue` takes `node` and stores it as a `node:<name>` label. A drained node takes no new sessions, including a new session in one of its existing worktrees, and its running sessions finish. The TUI has no workspace command list, so nothing was added there. Capability constant `API_NODE_CONTROL` is 26.

## 8. The real two machine check

Run on 3 Dec by slice 12. The primary is this desktop (the user's real server, master af13b71, API 27). The node is the MacBook Pro (M1 Pro, 16 GB, macOS 26, on Wi-Fi), paired with a link made by `agentbench nodes link --name mac`, saved to a file and read with `worker --primary-file`. The Mac is shared with other workers and was never idle: its load average was 4.7 to 9.5 during every measurement below, and its swap sat at 7 to 8 GB used before anything ran, so the numbers are a floor for a busy shared box, not for a clean one.

**What happened**

- Issue #1849 (a docs paragraph about the link frame limit, goal g1, label `node:mac`) was placed on the node by the autopilot, which cloned the project on the Mac, made the worktree, ran the session's tools there, built and ran `cargo test -p agentbench-server --lib link::` (14 passed) and committed on its branch. The session reported through the normal flow, was fetched back to the primary as branch `issue-1849-document-the-node-link-frame-limit-in-do` (commit 11eebeb) and went to review for the supervisor to judge and merge.
- The first placement failed with `destination path ... already exists` because an old, unrelated non git folder sat at the node's `~/git/agentbench`. The autopilot logged it, left the issue in todo and did not fall back to the primary. After the folder was moved the next tick placed it.
- Two bugs found and fixed by the check: the mirror of skills and bin is one 34 MB message and the websocket default of 16 MiB refused it, so the link dropped every 4 s and the node never stayed up (limit now 256 MiB, test `a_mirror_sized_frame_crosses_the_link`); and a macOS node reported no memory, swap or load at all (`known: false`), now read with sysinfo (test `sysinfo_readings_carry_memory_swap_and_load`).
- The LaunchAgent in `packaging/macos` was bootstrapped from a ssh session and could not reach the LAN (`No route to host`, macOS local network privacy for a process with no GUI parent). The node ran as a plain background process for the check. A LaunchDaemon without a `UserName` ran but as root has no home, and was removed. Installing the unit so that it can reach the LAN needs a user in front of the Mac to allow it once: log in at the Mac's screen (or over screen sharing), run `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.v0l.agentbench-worker.plist` from Terminal there, and accept the "would like to find and connect to devices on your local network" prompt once. Bootstrapping over ssh never shows the prompt, so the process keeps getting `No route to host`. After the allowance the agent survives reboots and reconnects without a prompt.

**Measured**

| What | Value |
|---|---|
| Tool call latency, `bash` | p50 124 ms, p95 141 ms (30 calls) |
| `search_files` | p50 115 ms, p95 139 ms (28 calls) |
| `write_file` | p50 138 ms, p95 149 ms (10 calls) |
| `read_file` | p50 21 ms, p95 139 ms, max 548 ms (28 calls) |
| Link round trip | 2.4 ms smoothed TCP rtt idle, ping avg 32 ms with 106 ms max on the Wi-Fi during the run |
| Bytes on the link | 71.8 KB primary to node and 101.8 KB node to primary over 250 s and 108 tool calls, about 0.7 KB and 0.9 KB per call including the 10 s readings frames; the 34 MB mirror was a one time cost of 117 MB sent over the first three minutes of the node's life (twice, because of the old limit) |
| Primary `MemAvailable` | 27.0 GB before, minimum 25.6 GB during (other sessions run on the same machine) |
| Primary PSI memory | some avg10 0.04 before, full avg10 at most 0.93 during |
| Node worker resident size | 18 to 30 MB |
| Node peak resident size of the build | 1.5 GB summed over cargo and rustc, 4 jobs |
| Build time on the node | 2 m 22 s for a cold release build of `agentbench-server` outside the link, 1 m 23 s incremental; the session's `cargo test link::` took 172 s cold on the Mac under its load |

Latencies are the time from the assistant message to its tool result in the transcript, so they include the guard and the node's process spawn. They show the cost is a few tens of ms over the link and the rest is process start on a loaded laptop.

**Link drop during a build**

With a `cargo build` running as a background job on the node, the link was cut with `ss -K` on the primary at 11:18:56. The node logged `node link down: Connection reset by peer`, redialled after 1 s and was linked again at 11:18:57, so the drop lasted about 1 s. The job kept running on the node and exited 0. The session's first `bash_output` after the drop answered `node mac lost`, the second answered `exited 0`, and the build's own output tail was not returned. Fixed in #1851: `job_output` is now a tracked call on the node like `bash`, so the node keeps its answer while the link is down and replays it on reattach, and the session sees it as a notice (`job_output finished while the node was away`).

Screenshots of the Nodes view with the real node: `cluster-nodes-1280x800.png` and `cluster-nodes-390x844.png`.

![Nodes at 1280x800](cluster-nodes-1280x800.png)

![Nodes at 390x844](cluster-nodes-390x844.png)

## Linux worker node

Written from the first Linux node, set up by hand on 4 Dec: a Debian 13 box with an i9-14900K, 32 threads (`nproc` 32) and 62 GB. These are the steps that worked, in order.

1. Make a user for the worker, here `agentbench`, and run `loginctl enable-linger agentbench` so its user manager runs without a login.
2. As root, install the packages: `build-essential pkg-config libssl-dev ca-certificates git rsync unzip jq ripgrep`. As the worker user, install Rust through rustup (profile minimal, with `clippy` and `rustfmt`) and bun.
3. Put the binary at `~/.cargo/bin/agentbench-server`. It must be the same version as the primary, the link refuses a different one.
4. On the primary run `agentbench nodes link --name <node>`. The link carries `url=http://127.0.0.1:7420`, which a node cannot reach. Replace the url value with the primary's LAN address, URL encoded, and keep the scheme the primary serves (https, with the pinned fingerprint in `fp=`). Save it as `~/.config/agentbench/primary-link` with mode 600.
5. Copy `packaging/linux/agentbench-worker.service` to `~/.config/systemd/user/`, then run `systemctl --user daemon-reload && systemctl --user enable --now agentbench-worker.service`.
6. Add the drop-in `~/.config/systemd/user/agentbench-worker.service.d/path.conf`:

```ini
[Service]
Environment=PATH=%h/.cargo/bin:%h/.bun/bin:/usr/local/bin:/usr/bin:/bin
Environment=CARGO_BUILD_JOBS=16
```

   Git identity needs no setting on the node. The primary sends `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL` with each call, read from `git config user.name` and `user.email` in that worktree's project on the primary (the global config when the project sets none), and signing is turned off on the node. A commit made on a node carries the primary's user, and the node needs no gitconfig.

   A systemd user service starts with a bare PATH, so without this a tool call cannot find cargo or bun. Run `systemctl --user daemon-reload && systemctl --user restart agentbench-worker.service` after writing it.
7. On the primary, `agentbench nodes` shows the node `ok` with load, sessions and disk free.

**Traps**

- The link url is `127.0.0.1` because the primary builds it from its own listen address. Edit it by hand as in step 4.
- The node needs the primary's version exactly. After the primary is upgraded, install the same version on the node.
- The unit has `Restart=always`, so a restarted worker shows `offline` on the primary for about a second.
- A stale `~/git/<project>` folder on the node that is not a git checkout makes the first placement fail with `destination path ... already exists` (see section 8). Move it away.

**Proof on this node**

`cargo test -p agentbench-server --lib link::` built cold and passed (15 tests) in 57 s on this node, including the crate downloads, against 172 s on the Mac under its load in section 8. `nproc` is 32.

## 9. Out of scope

Moving the supervisor or database off the primary, a model proxy, more than one primary, running the agent loop on a node, live migration of a running session between nodes.

## Why this is not the dropped design

The design dropped on 16 Nov (patches in `~/git/.worktrees/leftover-patches/agentbench-689-*`) made a node a full server that ran its own agent loop. That forced a model proxy (the node needed the primary's keys), a mirrored transcript and shadow session rows (the node had the conversation), a custom ChaCha20 link with a SPAKE2 pairing code, and a session API tunnelled both ways. About 4,600 lines were written before the user stopped it.

Here the loop stays on the primary, so there is no model proxy, no transcript sync, no shadow sessions and no forwarded session API: only tool calls cross. The link is the TLS and pinning already merged in #1729, and pairing is the link from `pairing.rs`. Kept from the old design: outbound dialling so NAT works, heartbeats carrying resources, a git bundle for projects with no remote, revoke, and the threat model's split between what a node and the primary can do.

It also does not replace workspaces (`docs/multi-server.md`). A workspace is a separate server with its own supervisor; a node is extra hands for one workspace.

## Slices

Filed as issues with `depends_on` in this order, goal g1, backlog:

| Issue | Slice | Depends on |
|---|---|---|
| #1766 | 1. `ToolHost` trait and `LocalHost`, refactor only, every test unchanged | |
| #1767 | 2. Worker process and channel: pairing link, TLS pin, heartbeat, reconnect, version check, per session token | #1766 |
| #1768 | 3. Remote bash, background jobs and file tools | #1767 |
| #1769 | 4. Remote git, worktrees on nodes, the branch back path | #1768 |
| #1770 | 5. Remote language servers, search, browser and MCP | #1768 |
| #1771 | 6. Shared tools and skills mirror | #1767 |
| #1772 | 7. Per node pressure readings and placement in the autopilot, caps and `needs` labels | #1769 |
| #1773 | 8. Failure handling: node lost, park, reattach, resume | #1769 |
| #1774 | 9. CLI, API and supervisor tools | #1772 |
| #1775 | 10. Nodes view in the app, mockups first | #1774 |
| #1776 | 11. Install with Docker and service units on Linux, macOS and Windows | #1767 |
| #1777 | 12. Real two machine check, one issue worked on a node and merged | all of the above |

Separate from the slices, #1778 tracks the primary's own 17 GB resident size, which nodes do not reduce.
