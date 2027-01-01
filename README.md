<img src="assets/icon.svg" width="64" alt="">

# agentbench

A small server that runs coding agents in your git projects and keeps an issue
tracker beside them, and a bench-style window onto it for desktop, web and
Android.

A **project** is a git repository's main checkout. Every **worktree** off it is
a branch an agent can work in, and every **session** is a chat with one agent
pinned to one worktree. Click a worktree to start a chat in it. Worktrees an agent makes on its own are
picked up within 15 seconds. **Issues** belong to a project; starting an agent
on one gives it a fresh worktree named after the issue and moves the issue to
doing.

The **projects** tab lists every project with its automation level, running
agents, issue counts, vision and last activity, filtered and sorted. Opening one
shows its overview, vision and goals with issue counts, agents at work, issues,
memory notes and recent activity, stacked so it reads on a phone.

Everything lives in one SQLite file. The window talks to the server only over
its REST API, so it can sit on another machine.

## Install

Download a `.deb`, `.msi`, `.dmg` or archive for your platform from the
[releases](https://github.com/v0l/agentbench/releases). Each release lists its
changes in [CHANGELOG.md](CHANGELOG.md).

## Window log and stall check

The window logs through `tracing` to `agentbench/logs/agentbench-app.<date>.log` in the user data directory (`~/.local/share` on Linux), 7 daily files, plus stderr. `AGENTBENCH_LOG` sets the level (for example `debug`), and a `level` file in that folder changes it while the window runs. Every UI stall (a frame blocked longer than a limit derived from the idle frame times and the display refresh) is logged once with the phase it blocked in, with a frame summary every minute. `agentbench stall-check [--seconds N] [--delay-ms N] [--json]` walks the window headless on lavapipe (set `VK_ICD_FILENAMES` and `__EGL_VENDOR_LIBRARY_FILENAMES`) and exits 1 when it finds a stall.

## Run

```sh
cargo run --release -p agentbench
```

The window plays video and sound with FFmpeg, so a build needs its libraries. Debian and Ubuntu: `libavcodec-dev libavformat-dev libavfilter-dev libavutil-dev libswresample-dev libswscale-dev libpipewire-0.3-dev libasound2-dev libclang-dev`. macOS: `brew install ffmpeg pkgconf`. Windows: LLVM, and `FFMPEG_DIR` set to a shared FFmpeg development build. `packaging/media-libs.sh` makes the static libraries the releases use. `agentbench play-check <file>` plays a file headless and prints what happened.

Voice input and read aloud run in the inference-bench engine, which the server starts as a child
process on the GPU with the most free memory (or `[speech] gpu = N` in `agentbench.toml`), and on
the CPU when no card has room. Install it with
`cargo install --locked --git https://github.com/v0l/inference-bench inference-bench-server`; the
agentbench build itself needs no GPU toolkit.

The window starts the server in the background if it is not already running,
and connects to it. The server keeps running after the window closes so agents
carry on, and a later window reuses it. To use a server on another machine
instead, pick remote under **settings**.

The **settings** key holds everything: which server, the window's font, code
font and text size (any font installed on the machine, kept on this device),
and the native agent's model, levels and chat titles (kept on the server).

The same binary is the server: `agentbench serve`, `agentbench add ~/git/snort`,
`agentbench token`, `native agents`. `agentbench-server` is the same commands
without the window, for headless machines.

The server listens on `127.0.0.1:7420`; set `listen` in `agentbench.toml` to
change it. It serves https with its own self signed certificate, made on first
start under `$AGENTBENCH_HOME/tls/` (`server.crt`, `server.key`, mode 600) and
kept until you run `agentbench-server tls rotate`. Plain http is answered only
from this machine unless `[tls] allow_plain = true`; a non loopback `listen`
with `[tls] enabled = false` and no `allow_plain` is refused at start.

### Connecting to a server

**Upgrading.** Workspaces that reach a server over plain `http://` from another machine (a phone, the Windows box) stop connecting after the server upgrade, because plain http is now answered only from this machine. The server logs one line per remote address: `plain http refused from <addr>; pair again or set [tls] allow_plain`. Fix it by running `agentbench-server connect` on the server and pairing again with the new https link, or keep the old behaviour with `allow_plain = true` under `[tls]` in `agentbench.toml`. The window and the CLI on the server's own machine keep working without any change.

`agentbench-server connect` prints the address, the token, the certificate
fingerprint and a pairing link, `agentbench://pair?url=...&token=...&name=...&fp=<sha256>`.
Paste the link in Add a workspace (or scan it on a phone) and the address,
token and fingerprint are stored together. Adding by hand with an https address
that no known authority signed shows the certificate (fingerprint, subject,
validity) and asks you to trust it once; the fingerprint is then pinned. A
pinned workspace accepts exactly that certificate, ignoring names and expiry,
and refuses any other, naming both fingerprints. After `tls rotate`, pair again.
With no pin, https uses the normal web roots, so a server behind a real
certificate works. `agentbench-server tls fingerprint` prints the fingerprint to
compare. The CLI and agents take `--fingerprint` or `AGENTBENCH_FINGERPRINT`.
`/health` lists `tls_warnings` when the certificate expires in under 30 days or
does not name the listen address. Every `/api` route needs
`Authorization: Bearer <token>`;
`agentbench token --rotate` makes a new one. Its log is `server.log` beside the
database.

Data lives in `$AGENTBENCH_HOME` (default `~/.local/share/agentbench`):
`agentbench.db` and an optional `agentbench.toml`.

### Restarting without cutting turns

When the server drains for a restart it starts no new turns and no new tool calls. Each
running turn finishes the tool call it is in, then is parked at that boundary: its output
is kept and, once the server is back, the turn carries on from there with no restart
prompt. A message sent meanwhile waits and starts after the restart. Only a tool call that
is still running after `restart_drain_secs` (600 by default, set under **settings**) is
interrupted; that turn resumes with the note "The server restarted at HH:MM; continue
where you left off". Agents other than the built in one have no tool boundary to park at,
so their turns are waited for and cut at the same limit. On SIGTERM under systemd
(`systemctl stop`) the wait is capped at 20 seconds so it ends inside the unit's stop
timeout. A second signal stops at once.

To restart, use the command rather than `systemctl restart`:

```sh
agentbench-server restart                # waits for running turns, then restarts
agentbench-server restart --drain-secs 30
```

`agentbench-server routes` lists every API route with the module that serves it, and `agentbench-server api-timing --store <copy>` times every GET route against a copy of the store (made with `sqlite3 .backup`; the live store is refused).

It prints how many turns it waited for, how many finished, which were parked and which
were interrupted. The **restart server** key under settings does the same, and the supervisor has a
`restart_server` tool that asks you first unless you switch it on in settings. Under
systemd the server parks the turns, then exits with code 75 by itself and systemd starts
it again; elsewhere it runs itself again in place. Because the server exits on its own,
the drain does not depend on `TimeoutStopSec`, and the usual unit works as it is:

```ini
[Service]
ExecStart=%h/.cargo/bin/agentbench-server --listen 0.0.0.0:7420 serve
Restart=on-failure
RestartSec=3
KillMode=control-group
TimeoutStopSec=30
```

`Restart=on-failure` is what brings it back after the exit code 75.

## Remote workspace with Docker

The `Dockerfile` at the root builds an image that runs `agentbench-server serve` and nothing
else: no window, no GPU, speech on the CPU. It has git, curl, ssh, bash and a C toolchain
for agents to work in a repo, and runs as user `agent` (uid 1000). Everything it keeps is in
the `/data` volume: the database and token, the memory notes in `/data/memory`, and repos
in `/data/git` with their worktrees beside them in `/data/git/.worktrees`.

```sh
docker build -t agentbench-server .
docker run -d --name agentbench --restart unless-stopped --stop-timeout 150 \
  -p 7420:7420 -v agentbench:/data \
  -e AGENTBENCH_MODEL_URL=http://10.0.0.5:8001/v1 \
  -e AGENTBENCH_MODEL=qwen3-coder \
  -e AGENTBENCH_MODEL_KEY=sk-... \
  agentbench-server
```

Or with compose:

```yaml
services:
  agentbench:
    build: .
    image: agentbench-server
    restart: unless-stopped
    stop_grace_period: 150s
    ports:
      - "7420:7420"
    volumes:
      - agentbench:/data
    environment:
      AGENTBENCH_MODEL_URL: http://10.0.0.5:8001/v1
      AGENTBENCH_MODEL: qwen3-coder
      AGENTBENCH_MODEL_KEY: ${AGENTBENCH_MODEL_KEY}
      AGENTBENCH_NAME: build-box
      GIT_AUTHOR_NAME: agentbench
      GIT_AUTHOR_EMAIL: agentbench@example.com
      GIT_COMMITTER_NAME: agentbench
      GIT_COMMITTER_EMAIL: agentbench@example.com
volumes:
  agentbench:
```

The model variables are read once, on the first start with no model saved:
`AGENTBENCH_MODEL_URL` (an OpenAI style `/v1` address), `AGENTBENCH_MODEL`,
`AGENTBENCH_MODEL_KEY`, and `AGENTBENCH_MODEL_LOW`, `AGENTBENCH_MODEL_MED` and
`AGENTBENCH_MODEL_HIGH` for the levels. After that the saved model wins, so a change made
under **settings** in the window is kept across restarts. The log says the model was set
and whether a key was given, never the key.

`--stop-timeout 150` (or `stop_grace_period`) gives running turns the 120 second drain
before Docker kills them; Docker's default of 10 seconds cuts them off.

To add the workspace to a window, ask the container for its address and token:

```sh
docker exec agentbench agentbench-server connect --url http://10.0.0.7:7420
```

```
name   build-box
url    http://10.0.0.7:7420
token  4ce52443...

In the window, open Add a workspace and paste this into the address field:
agentbench://pair?url=http%3A%2F%2F10.0.0.7%3A7420&token=4ce52443...&name=build-box
```

Paste the last line into the address field of **Add a workspace** (the + in the bar) and the
name, address and token fill in. Give `--url` the address the window reaches, the host's
and not the container's; without it `connect` uses the listen address, with `0.0.0.0`
replaced by the machine's own address, which inside a container is the container's.
`--name` or `AGENTBENCH_NAME` sets the name, the host name otherwise.

To work on a repo, clone it into the volume and add it as a project:

```sh
docker exec agentbench git clone https://github.com/you/repo.git /data/git/repo
docker exec agentbench agentbench-server add /data/git/repo
```

For a private repo, put a deploy key in `/home/agent/.ssh` (mount it read only with
`-v ~/.ssh/deploy:/home/agent/.ssh:ro`) or clone over https with a token. `/home/agent` is
not in the volume, so settings made with `git config --global` there are lost when the
container is made again; give the git identity as the `GIT_*` variables above.

The token is the only thing between the network and an agent that runs commands in the
container. Keep port 7420 on a LAN or a VPN, or put it behind a TLS reverse proxy and give
the window its `https://` address. Never expose 7420 to the internet without one.
`agentbench-server token --rotate` inside the container makes a new token.

## Worker nodes

A node is another machine that runs agent commands for a primary. The primary keeps the
database, the supervisor, autopilot, notes, model keys and transcripts. A node runs the same
binary as `agentbench-server worker`, dials out to the primary over its pinned TLS
certificate, and runs bash calls, builds and git in its own worktrees. It starts no
supervisor, autopilot, speech or listener, so it needs no open port.

**Pairing.** On the primary (TLS on), make a one time link and give the node its address:

```sh
agentbench-server worker-link --name build-box --url https://10.0.0.2:7420
```

Put the printed `agentbench://pair?...` link where the node reads it, then start the node.
The link works once. The node stores the primary address, the pinned fingerprint and its
own secret in `worker.json` under its home, and later starts need no link. Keep the link
out of argv and shell history: use `AGENTBENCH_PRIMARY_LINK` or a file named by
`AGENTBENCH_PRIMARY_LINK_FILE` (or `--primary-file`).

**Docker.** The image has a `worker` target. `/data` holds the node home, clones and
worktrees.

```sh
docker build --target worker -t agentbench-worker .
printf '%s' 'agentbench://pair?...' > primary-link
docker compose -f packaging/docker/worker-compose.yml up -d
```

**Linux.** Copy `packaging/linux/agentbench-worker.service` to `~/.config/systemd/user/`,
save the link to `~/.config/agentbench/primary-link`, then
`systemctl --user enable --now agentbench-worker`. Once paired the link file is not read
again and can be deleted.

**macOS.** Save the link to `~/Library/Application Support/agentbench/primary-link`, copy
`packaging/macos/io.v0l.agentbench-worker.plist` to `~/Library/LaunchAgents/` and run
`launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.v0l.agentbench-worker.plist`.
Stop it with `launchctl bootout gui/$(id -u)/io.v0l.agentbench-worker`.

**Windows.** Save the link to `%APPDATA%\agentbench\primary-link` and run
`packaging/windows/agentbench-worker.ps1`. It registers a scheduled task that starts the
node at logon and restarts it on failure. `-Remove` deletes it.

**Drain and revoke.** On the primary, `POST /api/nodes/{id}/drain` stops new sessions
landing on a node and lets running ones finish. `DELETE /api/nodes/{id}` revokes it: its
secret stops working, the link closes and its sessions show `node revoked`. A node on a
different version than the primary is refused with a line in its log; update it.

**Security.** Pair a node only with a primary you control: the primary can do anything
the node's user can. A compromised node can run commands as its own user in its own
worktrees, read the secrets filled into calls placed on it, and use the scoped session
tokens of its own live sessions. It cannot read the primary's database, keys, other
projects or other nodes. The server token never reaches a node. Design and limits are in
[docs/cluster.md](docs/cluster.md).

## Chatting in a terminal

```sh
agentbench chat                      # a standalone chat in this folder
agentbench chat summarise ~/notes.md # first message given on the command line
agentbench chat --bare               # no memory notes, skills or MCP servers
agentbench chat --save               # keep a plain transcript under the data folder
agentbench chat --server             # a tracked chat on the server
agentbench chat -c                   # carry on with the latest tracked chat
agentbench chat --server --project snort
```

The default is a standalone chat for one-off questions. The agent runs inside the `chat`
process in the current folder, with the same model, prices and language servers as the
server (read from `agentbench.toml` and the saved model settings, read-only). It starts no
server, needs no token, writes nothing to the database and shows nowhere else: the
conversation lives in memory and goes when you leave, and long chats still fold and compact.
The tracker and supervisor tools (issues, sessions, `remember`, `recall`, autopilot) are not
offered. Memory notes, the user instruction files and skills are read-only context; leave them
out with `--no-memory`, `--no-skills` and `--no-mcp`, or all three with `--bare`. `--save`
writes `chat-<time>.md` under `chats/` in the data folder when the chat ends.

`--server` (also `--tracked`, `-c`, `--project` and `--agent`) uses the server instead: it starts
it if it is not running, or use `--url` and `--token` (or `AGENTBENCH_URL` and
`AGENTBENCH_TOKEN`) for one on another machine. It is the same chat as in the window, so the
two show each other's messages. Enter sends, alt+enter or `\` then enter
adds a line, up recalls earlier messages, esc stops the agent, ctrl+o shows tool output
and thinking, and `/help` lists the rest. Leaving (ctrl+c twice, ctrl+d or `/quit`) does not
stop the agent.

## Watching several chats

The five keys beside **settings** tile the chat area: one chat, two side by side, two
stacked, a 2x2 grid or a 3x2 grid. Click in a tile to focus it (it gets the bright border), then click
a chat in the list and it replaces what that tile shows; the other tiles stay put. Clicking
a chat that is already on screen just focuses its tile. The focused tile is the one that
gets dropped or pasted files and that **new chat** fills. Each tile has its own draft.
Narrow windows show one chat.

## GitHub issues and pull requests

A project can take its work from its GitHub repo instead of the built-in tracker: issues people open there are triaged by the autopilot, ready ones are worked and turned into pull requests, and pull requests are reviewed. Nothing is posted or merged until you approve it in the project's outbox. See [docs/github-flow.md](docs/github-flow.md) for the trust rules, the post modes, the webhook and how to turn it off.

## Taking control of a supervised session

A session the supervisor or the autopilot started reports to its parent. To work in it yourself, right click it and choose **take control**: it is released, shows as user controlled, and the supervisor and autopilot stop messaging, judging, nudging or merging it. Chatting in it does not release it by itself. **hand back to supervisor** (or the supervisor's `watch_session` with `adopt`) puts it under the supervisor again. The same is `POST /api/sessions/{id}/release` and `/adopt`.

## Agents

`agentbench` is the built in agent: it talks to any OpenAI compatible server, works
in the session's worktree with file tools and bash, searches the web
(`web_search`) and reads, queries (`prompt`, answered by the title model) or downloads pages
(`web_fetch`), loads skills from
`~/.agents/skills`, looks for new ones in the skills.sh directory (`find_skills`, which
never installs anything itself), and has tools for the tracker (`list_issues`, `get_issue`,
`file_issue`, `update_issue`, `comment_on_issue`) and
`ask_user`, which puts a question in the chat and waits for the answer. Options
show one to a row, `multiple` lets the user tick several, and `questions` asks a
whole set at once, answered together. A
message sent while it works steers it at the next step.

Beyond that it can:

- run things in the background: `bash` with `background` answers with a handle,
  `bash_output` reads what it printed since the last look and `bash_kill` stops it;
- hand work to other agents: `start_session` (an issue or a prompt, in its own
  worktree), `wait_for_session`, `send_message`, and `list_sessions`,
  `read_session` and `session_status` to watch them. `start_session` can name
  another `project` (`list_projects`), but the chat first asks you: *Allow once*,
  *Always allow in that project*, *Always allow, any project* or *Deny*. The
  agent cannot grant this itself. `GET`/`DELETE /api/settings/cross-project`
  shows and clears the standing permissions;
- split its own work: `start_children` gives several children a worktree each,
  `wait_for_children` reports their replies and diffs, `merge_child` merges one
  back and closes it;
- manage worktrees with `list_worktrees` and `create_worktree`. `close_session`
  stops a session, deletes its chat and, when it was the last one in its
  worktree, removes a clean worktree and deletes its branch if merged. A dirty
  tree (unless `force`) or an unmerged branch is kept and the result says why.
  It never removes the main worktree or the caller's own. For a worktree with no
  session left, pass `worktree` (id) or `branch` instead of `id`. Closing a chat
  in the app follows the same rule;
- ask for a new project with `add_project`: import a local checkout, create an
  empty repo, or clone an https or ssh remote (default `~/git/<name>`). Paths must
  be under the home folder. It never adds anything itself: it files a request the
  user confirms on a card (mode, path, name, remote, branch and HEAD, free disk
  for a clone) in the supervisor chat, and the asking session is told the new
  project id or the refusal;
- keep a checklist for the user to follow with `todo_write`;
- remember things about a project with `remember` and `recall`; the notes open
  every later session of that project;
- look at its own UI with `screenshot`, which needs Chrome, Chromium or Edge;
- tell the user with `notify_user`, a notice in the chat and a desktop
  notification where `notify-send` (Linux) or `osascript` (macOS) exists.

On first launch the window opens a setup: sign in with a Claude Code or Codex subscription (it runs `claude auth login` / `codex login` in a pane and never stores the login itself), or add an Anthropic key, an OpenAI key, an OpenAI compatible endpoint or a local model, then pick the low, medium, high and supervisor models. Keys are kept in the server's database. Run it again from settings, under *set up providers*.

Set its model in `agentbench.toml`:

```toml
[model]
url = "http://localhost:8001/v1"
model = "qwen3.8-27b"
key = "..."
```

Any other CLI that prints JSON lines can be added without code:

```toml
listen = "127.0.0.1:7420"

[[agent]]
name = "aider"
program = "aider"
args = ["--json", "--yes"]
resume_args = ["--session", "{session}"]
model_args = ["--model", "{model}"]
session = "/session_id"
text = "/message/content"
error = "/error"
input_tokens = "/usage/input"
output_tokens = "/usage/output"
```

The pointers are JSON pointers into each line. `{prompt}` in `args` passes the
prompt as an argument instead of stdin.

### MCP servers

The native agent can use MCP servers, local (stdio) or remote (streamable HTTP). It reads them
from `~/.agents/mcp.json` and then from `.mcp.json` in the worktree, where a server of the same
name replaces the global one, in the format other clients use:

```json
{
  "mcpServers": {
    "kicad": { "command": "node", "args": ["~/git/KiCAD-MCP-Server/dist/index.js"] },
    "docs": { "url": "https://bun.com/docs/mcp" },
    "ha": { "url": "https://ha.example/api/mcp", "headers": { "Authorization": "Bearer ${HA_TOKEN}" } }
  }
}
```

Their tools sit behind one `mcp` tool, so a dozen servers do not add hundreds of tools to every
request: with no arguments it lists the servers, with `server` it starts that one and lists its
tools, and with `server`, `tool` and `args` it calls one. A server starts the first time a chat
uses it, in that chat's worktree, and stops after 30 idle minutes. Pictures a tool sends back are
shown to the model. `${VAR}` is filled in from the server's environment, and `timeout` sets a
call's limit in seconds (300 by default). The old SSE transport and OAuth sign-in are not
supported. MCP servers run as you, with no sandbox, so add only ones you trust.

### Web search

`web_search` asks several providers and keeps only results that mention the query: a hit
must name enough of the query's words, and when the query has a rare word such as
`deepseek_v41`, `A30M` or `Qwen3.8`, it must name that one. When every provider answers with
unrelated pages, the tool retries with a shorter query, then with the rare words in quotes,
and otherwise says plainly that nothing relevant was found and what it tried, with each
engine's failure (a 202 bot check, a 429, a timeout). Every result names the provider it came
from. The order is:

1. keyed providers, asked together: Brave Search API, SearXNG, Kagi, Tavily and Exa;
2. developer sites, when the query or `domains` points there: GitHub (repositories, and code
   search for identifiers like `kv_source_layer_ids` when `gh` is logged in or `GITHUB_TOKEN`
   is set), Hugging Face for model names, crates.io and docs.rs, PyPI, arXiv and Stack Overflow;
3. keyless scrapers, one at a time until one answers: DuckDuckGo, DuckDuckGo lite, Bing and Brave.

With no keys it works on the developer sites and the scrapers alone. A keyed provider is
added by setting its key in the server's environment (`BRAVE_SEARCH_API_KEY`, `KAGI_API_KEY`,
`TAVILY_API_KEY`, `EXA_API_KEY`), or listed in `agentbench.toml`:

```toml
[web_search]
scrapers = true        # the keyless scrapers as a fallback
sites = true           # GitHub, Hugging Face and the other developer sites
deadline_secs = 25     # one search gives up after this

[[web_search.providers]]
type = "searxng"
url = "https://searx.example.org"

[[web_search.providers]]
type = "brave"
key_env = "BRAVE_SEARCH_API_KEY"

[[web_search.providers]]
type = "kagi"
key_file = "~/.agents/secrets/kagi"
```

Keys are only ever read from the environment (`key_env`) or a file (`key_file`), never
written in the config. A SearXNG instance must have the JSON format turned on. Settings,
agent, **web search** lists every provider with what it still needs and how it has done
(relevant, junk, empty, failed, average time), and **test search** runs the queries that
used to come back as junk through each one. A provider that fails or returns junk five times
in a row is noted in the autopilot feed. The same is `GET /api/web-search` and
`POST /api/web-search/test`. [docs/web-search-audit.md](docs/web-search-audit.md) has the
audit this came from.

### Code tools

The native agent can read code by its units instead of by raw text, through whatever
language servers are installed:

- `code_outline` breaks a file (or the top level of a folder) into modules, structs,
  enums, traits and functions, with the lines each covers.
- `code_find` takes an exact name (`Config::load`, `Shape::area`, optionally `kind`)
  and answers with the signature, location, source, and **every unit that uses it**.
  A name that matches nothing lists the names that contain it.
- `code_diagnostics` lists what the server reports for a file.

After the agent writes or edits a file, the server's *errors* in it are added to the
conversation as a message from the harness, without the agent asking (and once more
when they are fixed). `role = "developer"` sends it with the `developer` role that
OpenAI's API has for this; the default is `user`, which every server accepts.

Nothing is specific to a language, and nothing needs configuring. When the agent first
uses a code tool, the project is scanned (four levels down, skipping `target`,
`node_modules` and the like) for the files that give a language away, and each
language gets a server run from the outermost folder it was found in. A Rust
workspace is one server, not one per crate; a repo with a Go backend and a
`frontend/` gets one of each, each in its own folder.

| Language | Server | Found by |
| --- | --- | --- |
| Rust | `rust-analyzer` | `Cargo.toml` |
| Go | `gopls` | `go.mod`, `go.work` |
| TypeScript, JavaScript | `typescript-language-server` | `tsconfig.json`, `package.json`, `jsconfig.json` |
| Python | `pyright-langserver`, else `pylsp` | `pyproject.toml`, `setup.py`, `requirements.txt` |
| C, C++ | `clangd` | `compile_commands.json`, `CMakeLists.txt`, `compile_flags.txt` |
| Zig | `zls` | `build.zig` |
| Dart, Flutter | `dart language-server` | `pubspec.yaml` |
| Lua | `lua-language-server` | `.luarc.json` |

A server is looked for in the project's `node_modules/.bin`, on `PATH`, then in
`~/.cargo/bin`, `~/go/bin`, `~/.local/bin`, nvm's node folders and the like, since
a service started by systemd has a short `PATH`. A language whose server is missing
is reported with the command to install it, to the agent, on the chat's status line
(`LSP rust typescript indexing go missing`, hover for the detail), and in:

```
$ agentbench-server code ~/git/hub
go             .                            missing: go install golang.org/x/tools/gopls@latest
typescript     frontend                     missing: npm install -g typescript-language-server typescript
```

Add or replace any server in `agentbench.toml`:

```toml
[code]
diagnostics = true   # show errors after an edit
role = "user"        # or "developer"

[[code.lsp]]
name = "ruby"
command = "solargraph"
args = ["stdio"]
extensions = ["rb"]         # files it serves
markers = ["Gemfile"]       # files that show a project uses it; none means every project
install = "gem install solargraph"
# language = "ruby"         # the language id sent to it, default the name
# ids = { erb = "erb" }     # language id by extension
# options = { }             # initializationOptions
```

A server starts the first time it is needed, one per project folder, and stops after
twenty idle minutes. An empty `command` turns a built-in one off.

## Attachments

Drop files on the chat, paste a picture with ctrl+v, or use **attach**. Up to 8
files of 20 MB each go with a message and are kept with the chat. The agentbench
agent is shown pictures, sound and video directly; CLI agents added in the
config are told where each file was written so they can read it.

## Prompt templates

A Markdown file in a prompts folder becomes a `/name` command in the app composer,
the terminal chat, the REST send endpoint and the supervisor's `start_session` and
`send_message` prompts. The text is expanded before the agent sees it, and the chat
shows a notice with the template name. An unknown `/name` is sent as written.

Folders, later ones override earlier ones with the same name: `~/.pi/agent/prompts`,
`~/.agents/prompts`, then `<repo>/.agents/prompts`. Files are re-read on use.

```markdown
---
description: Review staged git changes
argument-hint: "[focus]"
---
Review the staged changes. Focus on ${1:-correctness, security and error handling}.
```

`/review concurrency` runs it with `concurrency`. The syntax is pi's: `$1`, `$@`,
`$ARGUMENTS`, `${1:-default}`, `${@:-default}`, `${@:N}`, `${@:N:L}`. Arguments use
shell-like quotes (`"two words"`), an apostrophe inside a word is plain text, and
`\"` inside double quotes is a quote. `GET /api/projects/{id}/prompts` lists them.

## Chat titles

A new chat is named from the start of your first message. Once the agent has
answered, a small model reads the conversation and writes a proper title in its
place. It only ever replaces a title cut from your message; a title you gave,
or an issue's, is left alone. If the model is down the stand-in stays and the
next turn tries again. `/title` asks for a fresh one, and `/title my words`
sets it yourself.

The model is any OpenAI compatible server, so a small one beside the big one
works well (ollama, llama.cpp, vllm). Set it in the window: under **settings**, the
**chat titles** section below the model has its own address, key and model. Leave a field empty and it uses the
native agent's, so with nothing set the agent's own model names the chats.
Settings are saved on the server like the agent's model, and the key is never
read back or sent anywhere but the address beside it.

`agentbench.toml` can supply a default for a server that has not been set from the
window; what you save in the window wins.

```toml
[title_model]
url = "http://localhost:11434/v1"
model = "qwen2.5:1.5b"
```

## Large tool results

A native agent tool result longer than a limit is stored whole for the session and replaced in the conversation by a short reply: size, a summary for lists, JSON and build logs, the first and last lines and a handle (`r3`). The agent reads it back with `result_search` and `result_get`. The limit is derived, not set: the window, the compaction line, the measured bytes per token (`CTX_BYTES_PER_TOKEN`) and the results that fit one compaction cycle (`ctx::MEASURED`, from the stored sessions). The index is SQLite FTS5 in the store the server already opens through rusqlite, in `ctx_results` and `ctx_chunks`; rows go with the session. Before a roll or fold a snapshot of the asks, open items, decisions and live handles is put at the top of the summary.

```
agentbench ctx stats SESSION
agentbench ctx search SESSION QUERY [--handle r3]
agentbench ctx show SESSION:r3 [--range 120-180]
agentbench ctx replay SESSION     # context and bytes read before and after, per tool, and whether search finds the stored lines
agentbench ctx measure            # re-measures the two numbers below over the stored sessions
```

Where each constant comes from:

- `CTX_BYTES_PER_TOKEN` (2.1): bytes of a session's live messages over the context tokens the model server reported for it. `ctx measure` prints min, median and max over all native sessions (1.77 to 9.23 on 35 sessions, median 3.24); 2.1 is the low end, so the derived limit errs on storing more. A test re-measures it on a generated session (`crates/server/src/ctx_fixture.rs`, a deterministic generator of about 90 messages with made up projects, paths and documentation addresses; real recordings are never committed) and fails outside the observed spread. The spread (1.7 to 4.2) is the range seen on the real store by `ctx measure`; the generator's own text lands inside it.
- `ctx::MEASURED.results_per_fill` (326): tool results in the shortest compaction cycle seen in the stored sessions, printed by `ctx measure`. It sizes the snapshot kept at compaction: window x compaction line (the `compact_at` setting) x bytes per token / results per fill.
- `ctx::MEASURED.whole_result_bytes` (32945): the p99.9 tool result size on the real store (29268 results); a result up to this arrives whole. `ctx measure` prints it. On a small window it is lowered to the window fill divided by the `ROLLING_MIN` messages compaction always keeps.
- `ROW_TEXT_CHARS` (160): the existing issue row `body_start` length in `list_issues`, now shared with the snapshot's per-ask clip. It is a display width, not a measurement.
- `ctx::floor(tool)`: twice the length of the stub frame line for that tool, so a stub is never larger than what it replaces on a tiny window. It is a formula, not a setting.
- Probes per stored result: the `--probes` flag of `ctx replay` (default 3), spread evenly over the result's lines.
- `READ_SESSION_CHARS` (600): the old clip was 2000; 600 is the `chars` default and `chars` raises it to 20000.

## Quota and cost

The native agent reads `usage.cost_usd` and `usage.quota` (`window`, `used_pct`,
`resets_at`) from each reply, or the `x-yalr-cost-usd` and `x-yalr-quota-*`
headers, and polls `GET {server}/quota` every three minutes. The header bar of
the app and the status line of the TUI show it as `5h 62%, resets 14:30 UTC`,
with spend as `$1.20 today, $0.80 project`. `GET /api/usage` returns the same.

- At 75% and again at 90% of a window, every running chat gets one notice:
  `Quota 5h at 78%, resets at 14:30 UTC (in 2h 10m)`. The supervisor's system
  prompt carries the current quota beside the automation levels.
- A rate limit with a known reset (the server's `next_available_at`, else the
  retry-after) does not fail the chat. It waits, shown as `quota exhausted,
  resumes at HH:MM UTC`, and carries on at that time. A wait over an hour also
  raises a desktop notice.
- While any model server is exhausted the autopilot starts no workers, logs
  `paused for quota until HH:MM UTC`, and goes on after the reset.

An issue can say which model it needs: `model_level` is `low`, `med`, `high` or
unset (low). The label `model:high` (also `model:low`,
`model:med`) sets it too, which is how GitHub-mirrored issues carry it; the
column wins when both exist. The autopilot starts the worker on the model the
project's level table names (`agentbench issue levels <project> --high <model>`,
or the model levels fields on the project page). An empty entry means low is the
server's low model, med is the default model and high is the server's high
model. A level with no model available, or whose model is out of quota, is never
swapped for a cheaper one: the issue stays in todo with a note and a feed line
(an out-of-quota level is skipped for that tick and the next issue is tried).
Rework and rebase requests go to the same session, so they keep the level.
`start_session {issue}` without a model uses the issue's level, or low, and an issue
tagged high refuses a lower model unless `force` is set. Set it with
`file_issue` and `update_issue` (`model`), `agentbench issue new --model high`,
`agentbench issue set <id> --model med`, or the level control on the issue page
and form. Servers with API 9 or later support it.

The `top_model` setting (global, or per project through `top_model` on the
project) names the most expensive model: a start or a `set_model` that resolves
to it is refused unless the call passes `force: true`.

Every issue session takes one path, whether the autopilot picked the issue or
the supervisor started it with `start_session {issue}`: the worker finishes,
the supervisor gets one judge request and answers with `judge_session`, and at
ship or above a concluded_pass is merged and pushed, the issue goes to done,
and the session, its worktree and the merged branch are closed. `auto_close`
(on by default, in the autopilot panel and the `autopilot` tool) turns the
closing off. Label an issue `parked` to keep the picker off it. `merge_branch`
is for a branch with no issue.

When a merge does not go through, the comment names the branch, the main
branch, the head and the git error, and the autopilot retries on its own with a
backoff of 30 s, 2 min, 10 min, then every 30 min. A notice goes out at most
once an hour per project.

For a dirty main checkout the supervisor carries the choice out with the
`main_checkout` tool (ship level): `stash`, `commit` (needs `message`, main
branch only), `reset_paths` (`dry_run` first; a tracked modified file needs
`force`) and `ask_session`. All are refused during a merge or rebase.

| Cause | The session is told | Retries |
|---|---|---|
| Conflict found before merging | rebase onto main, the files | after the worker finishes again, 3 follow-ups per head, then `merge-blocked` |
| `git merge` failed, or the branch is not in main afterwards | the git error, run `git merge <main>` and resolve | same |
| Branch missing or moved since the verdict | the reason | same |
| The worker's worktree has uncommitted changes | commit or discard them | same |
| The main checkout has uncommitted changes | nothing; the supervisor gets a report with a reset, commit or stash recommendation (once per 15 minutes), the user only after 30 minutes unhandled | every tick once clean |
| The main checkout is on the wrong branch | nothing, the user is notified | every tick once fixed |
| Push failed after a local merge | nothing, the user is notified | the push is retried, never a second merge |

A worker on a model below the top level (anything but the `high` level) gets a
`check_in` message to the supervisor every `check_in_minutes` of a turn
(default 30), with its time on the issue, commits, dirty files, last bash
commands with exit codes, last `test result:` lines and compactions. The
supervisor answers with the `check_in` tool: `continue`, `message` (send text)
or `escalate`, which stops the session and starts a takeover in the same
worktree on `escalate_level` (`low` or `med`, default `med`). A check_in is marked stuck, and sent at once and
only once per signal, when the same test or build command failed
`stuck_failed_runs` times in a row (3), a test that passed now fails,
`stuck_compactions` compactions happened in one turn (2), or there was no commit
for `stuck_no_commit_minutes` (45) while dirty files grew. The session list
shows a `stuck` badge while the last check_in was stuck. `check_in_all` also
checks in on top-model sessions; `auto_escalate` (off) escalates stuck sessions
by itself and tells the supervisor. All of these are in the `autopilot` tool.

### Host pressure

Every 10 s the server reads `/proc/pressure/{cpu,memory,io}`, `/proc/meminfo`,
`/proc/loadavg`, `/proc/swaps`, `/proc/vmstat`, `/proc/diskstats` and the
resident memory of each process tree it started. When tasks stay stalled
the autopilot backs off: in `pressure` it starts workers only up to half the
cap (at least 1), in `critical` it starts none and tells each running worker
once what it measured, to keep working and to run heavy builds under
`nice -n 19` and a memory limit. It never asks a worker to wait. Load from
processes listed in `autopilot_pressure_intentional` (see docs/pressure.md)
is not counted at all. Running workers are never
stopped, and sessions the user started or took control of, and the supervisor,
are never messaged. Pressure clears after the cooldown with no rule firing,
then the cap comes back one worker per step. Every change goes to the
autopilot feed, the supervisor gets one notice per episode, and
`GET /api/autopilot` has `pressure {state, reason, since, readings,
effective_cap, configured_cap}`. `agentbench autopilot` and the app status line
show it as `scaled to 2 of 8: memory stall 30 percent; swapping 40 pages/s, swap 16 GB (swap on nvme1n1p1), swap disk queue 1.7 ms, writes 0.6 ms`.
Off Linux the readings are unknown and the state stays `ok`.

Harm is what the kernel measures as stalled work, never a device speed.

- `pressure`: PSI `memory some` or `io some` is above the stall line in both
  its 10 s and its 60 s average, for `_hold_secs`. The stall line is
  `_stall_pct` when a person sets it. Otherwise it is this host's own 95th
  percentile of `some avg10` over the last `_history_secs` (a day), and never
  under 5 percent. Until the server has a whole day of its own samples the
  line is 5 percent.
- `critical`: memory is about to run out. Either MemAvailable is under the
  largest worker's resident set over the last `_resident_secs` (the next
  build of that size cannot fit), or swap is over `_swap_full_pct` of
  SwapTotal while memory stall is rising (`some avg10` above `some avg60`).
  Critical needs two consecutive samples and `_critical_hold_secs`.
- Swapping (pages per second, swap used, the swap disk's queue and write
  latency) is only context in the reason text. It never triggers anything.
  An `ok` host that is swapping says so: `swapping 40 pages/s, swap 16 GB
  (swap on nvme1n1p1), swap disk queue 1.7 ms, writes 0.6 ms, no tasks
  stalled`, and one with old swap pages reads `swap 23 GB used, idle`.
- Memory stall in the first `_start_grace_secs` after the server starts is
  ignored while it pages, since a new server pages its own memory back in.

Every number that decides a state, and where it comes from:

| Number | Where it comes from |
|---|---|
| PSI `some avg10`, `some avg60` | the kernel: the share of wall time in which at least one task waited for memory or IO, over its own 10 s and 60 s windows |
| 95th percentile over a day | the host's own history: the stall level it passes in one sample out of 20 on its own normal day, so a box that always runs at 8 percent is not throttled at 8 percent |
| 5 percent floor | a share of time, not a device speed: a task waited 1 second out of every 20. It is the same on a fast NVMe and a slow SATA disk, because a slow disk that keeps up stalls nobody. It stops a host whose whole day sat at 0.4 percent from calling 1 percent pressure. The kernel's PSI document gives no level of its own, so this one is a setting (`_stall_pct`) |
| largest worker's resident set | measured here every 10 s from `/proc/<pid>/statm` over each process tree the server started, the largest kept for `_resident_secs` |
| 85 percent of SwapTotal | on this desktop SwapTotal is 48 GB, so 15 percent is 7.2 GB, about half of one full workspace `cargo test` (12 to 16 GB): past it the next build cannot be paged out whole. It only counts with memory stall rising, so old pages in a full swap never fire |
| hold, cooldown, recover times | how long a reading must last and how fast workers come back, not levels |

On Windows there is no PSI, so there is no stall reading and the stall rules never fire. The watch reads `GlobalMemoryStatusEx`: available physical memory, checked against the largest worker's resident set as on Linux, and the commit charge beyond physical memory as the swap figure. No threshold is invented for Windows.

Settings (rows of the `settings` table in `agentbench.db`, each named with the `autopilot_pressure_` prefix):

| Setting | Default | Meaning |
|---|---|---|
| `autopilot_pressure` | on | `off` turns the whole watch off; also the `pressure` switch of the `autopilot` tool and `PATCH /api/autopilot` |
| `autopilot_pressure_devices` | `$TMPDIR` (or /tmp) and the parent of `CARGO_TARGET_DIR` | comma separated paths or device names whose latency is shown in the readings |
| `_stall_pct` | 0 (derived) | pressure: memory or io `some` above this percent in both averages; 0 uses the host's own 95th percentile, at least 5 |
| `_history_secs` | 86400 | window of the host's own stall samples for the 95th percentile |
| `_swap_full_pct` | 85 | critical: swap used above this percent of SwapTotal while memory stall rises, 0 is off |
| `_resident_secs` | 600 | how long the largest worker's resident set is remembered |
| `_hold_secs` | 60 | how long a stall must hold |
| `_critical_hold_secs` | 30 | how long a critical reading must hold, and always two consecutive samples |
| `_start_grace_secs` | 60 | memory stall while paging is ignored this long after the server starts |
| `_cooldown_secs` | 300 | calm time before pressure clears |
| `_recover_secs` | 120 | one more worker each this many seconds after clearing |

The older settings `_io_full`, `_memory_some`, `_mem_available_gb`, `_swap_gb`,
`_swap_grow_gb`, `_cpu_some`, `_load_per_core`, `_write_ms`, `_critical_io_full`,
`_critical_memory_full`, `_critical_mem_available_gb`, `_disk_ratio`,
`_disk_floor_ms`, `_swap_share_pct`, `_baseline_secs`, `_swap_pages`,
`_critical_swap_pages` and `_critical_swap_gb` are no longer read and can be
deleted.

The aim is workers running all the time. When a project at autowork or above
(not built in, not paused) has had no `todo` or `doing` issue and no worker for
`idle_minutes` (60), the autopilot sends the supervisor one `idle:` message,
batched and numbered across every idle project not reported in the last
`idle_minutes`. Each entry has the vision summary, active goals and non goals,
the backlog (oldest first, 40 at most), the last 10 done issues, the last commit
date on the default branch and the minutes idle. The supervisor ends each project
with one of: promote backlog issues to todo and call `groom_done`, scope new todo
issues with `file_issue` (or a read only scoping worker with `start_session`), or
`pause_project` with a reason. Each project is its own open item and is closed by
any of those calls for it. The message repeats every `idle_minutes` while the
project stays idle. `idle_since` is kept in the store, so it survives a restart.
`groom` (on) and `idle_minutes` are in the `autopilot` tool.

A paused project (`paused: {reason, at, by}` on the project, set by
`pause_project` or `POST /api/projects/{id}/pause`) gets no idle messages. A todo
issue in it still starts. Filing a todo issue there, moving one to todo, a vision
change, `resume_project` or `POST /api/projects/{id}/resume` (the Resume button
in the app) resumes it, each with a feed line.

A `backlog` or `todo` issue with no goal and not marked off vision is never
started. It gets the `needs-judgement` label and, 15 minutes after it is filed or
loses its goal, the supervisor gets one `judge_issues <project>:` message listing
up to 10 such issues, newest first, with the vision. At most one message per
project every 15 minutes and five an hour in all; the first run sends the existing
backlog in batches the same way. The supervisor answers each issue with the
`judge_issue` tool: `serves_goal` (sets an active goal and keeps the state, so
a todo issue becomes startable), `off_vision` (flags it and moves it to backlog),
`needs_user` (labels it), `duplicate` (closes it, pointing at the other issue) or
`not_worth_doing` (closes it). Each verdict leaves a comment with the reason.
Issues labelled `parked`, or in backlog with `needs-gpu`, `needs-spark`,
`needs-both-gpus` or `blocked`, are left alone. Issues from untrusted GitHub
authors are fenced in the message and can be closed or labelled, never given a
goal. A project with no vision gets one line a day asking for one.
`judge_unset_goals` (on) is in the `autopilot` tool and on the settings page;
a project can override it with `set_automation` or its row on the projects page.

When a server sends no cost, it is worked out from a price table, in USD per
million tokens. Claude models have defaults; a model with no entry, such as a
local one, costs 0. Entries match the start of the model name, the longest wins,
and yours override the defaults:

```toml
[prices."claude-sonnet-4-5"]
input = 3.0
output = 15.0
cache_read = 0.3
cache_write = 3.75
```

## Switching models

A chat can move to a stronger model when it needs one, and back again.

Under **settings**, the **model levels** section sets up `low`, `medium` and `high`.
Each is a model and, if you like, a server and key of its own, so `high` can be
a hosted model while `low` is a local one. A level with no server uses the
native agent's; a level with its own server never sends it the native agent's key. A
level with no model is left out.

- **You:** `/model high` (or the **model** key above the chat) moves the chat to
  that level. `/model some-id` names a model on the native agent's server, and
  `/model` alone goes back to the default. It applies from the next turn.
- **The agent:** once any level is set up, the native agent gets a
  `switch_model` tool with `level` and `reason`. It can go up for a hard bug and
  down for mechanical work, and the switch takes effect on its next step, in the
  middle of a turn. The chat remembers it, and a notice in the transcript says
  what changed and why.

## Web and Android

```sh
cargo build -p agentbench --lib --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir web/pkg \
    target/wasm32-unknown-unknown/release/agentbench.wasm
agentbench-server --web web
```

The server then serves the app at `/`, and the page fills in its own address.

```sh
packaging/android/build.sh                 # debug APK, target/android/agentbench.apk
RELEASE=1 KEYSTORE=... KEYSTORE_PASS=... packaging/android/build.sh   # signed release
ABI=x86_64 packaging/android/build.sh      # emulator
```

That script is the only Android build (needs `cargo-ndk`, the SDK and NDK). `cargo apk` does not ship the Kotlin activity, so paste and notifications break.

On Android, push to talk sends the text by itself: after a take is turned into text, the draft shows "Sending in 3, tap to cancel or edit" and sends when it ends. Typing, tapping the draft, a new take or leaving the chat cancels it, and `/` commands and silence are never sent. Settings, speech, `auto send` (on by default on Android, off on desktop) and `auto send delay` (1 to 30 seconds, default 3).

## API

| route | |
|---|---|
| `GET /api/overview` | projects, worktrees, issues, sessions, agents and the change cursor |
| `GET /api/changes?since=N&wait=20` | long poll, returns when something changed |
| `GET /api/changes?kinds=attention&since=N&epoch=E&wait=20` | the status-only attention feed: each row is `{kind, id, status, title, project, managed}`, `managed` true when a parent session or the autopilot handles the chat, so a phone can stay quiet for it |
| `POST /api/projects` `{path, name?, create?}` | add a repository; `create` makes the folder and runs `git init` when it is missing or not a repo |
| `POST /api/projects/{id}/worktrees` `{branch}` | make a worktree |
| `DELETE /api/worktrees/{id}?force=true` | remove one, the branch is kept |
| `POST /api/issues` `{project_id, title, body}` | file an issue |
| `PATCH /api/issues/{id}` | change title, body, state, priority, labels |
| `POST /api/issues/{id}/comments` `{body}` | comment |
| `POST /api/issues/{id}/start` `{agent, place, model?, prompt?}` | run an agent on it |
| `POST /api/sessions` `{project_id, agent, place, prompt?}` | start an agent |
| `GET /api/sessions/{id}/messages?after=N` | transcript |
| `POST /api/sessions/{id}/messages` `{text, attachments?, voice?}` | next turn; each attachment is `{name, mime, data}`, data base64; `voice: true` marks text from speech recognition and the server starts it with `SST ` once (a text already starting with SST is left alone), so the stored message and the agent both see the tag |
| `GET /api/sessions/{id}/attachments/{file}` | the bytes of a file sent in that chat |
| `POST /api/sessions/{id}/answer` `{question, answer}` | answer an agent's question |
| `POST /api/sessions/{id}/release`, `/adopt` | take a session from the supervisor, or hand it back |
| `POST /api/sessions/{id}/interrupt` | stop the turn; replies `{interrupted, queued}` with the unread messages it took back |

Ship settings per project (`PATCH /api/projects/{id}` or `agentbench projects set-ship-remote` and `set-open-pull-requests`): `ship_remote` names the git remote ship pushes to, branch pushes and pull requests included; unset is origin, else the first remote. `open_pull_requests` is what happens when the main branch push is refused as protected: `protected_only` (the default) pushes the issue branch and opens one pull request with the commit subject as its title; `never` refuses with the reason instead; `always` opens a pull request on every ship, main never pushed.

Sessions are named by UUID, so a deleted chat's id is never handed to a new one.
Projects, worktrees, issues and messages keep plain numbers.

`place` is `{"kind": "main"}`, `{"kind": "existing", "worktree_id": 3}` or
`{"kind": "new", "branch": "fix-login"}`.

## License

GPL-3.0-only. See [LICENSE](LICENSE).
