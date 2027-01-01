# Build directory disk use

Every directory directly under the build root (`cargo_target_root`, default `/mnt/data/cargo-target`) is listed, sized and given an owner and a policy. Nothing is deleted unless the policy says so, and the first thing every command does is a dry run.

## Owners and tiers

| Owner | What it is | Deleted when |
|---|---|---|
| issue | `<project>-<issue>` and `<project>-<issue>-<tail>`, the issue is known to the tracker | untouched for `cargo_target_issue_hours` (default 6) and, unless the issue is done, no open session is on the issue and its worktree branch is merged or gone |
| shared | a directory named exactly like a project | untouched for `cargo_target_idle_days` (default 2) and no session of the project is running |
| merge gate | `<project>-merge` | untouched for `cargo_target_idle_days`, or over `cargo_target_merge_max_gb` (default 100, 0 for no cap) just before a gate run |
| hand named | anything else, including `<project>-supervisor*` and unknown names | untouched for `cargo_target_hand_hours` (default 24) |
| cache | `.sccache`, `sccache`, `tools`, `ffmpeg-webos-*` | never |
| trash | `.trash-*`, left by an interrupted delete | at once |

Every directory untouched for `cargo_target_idle_days` (default 2) is deleted whatever its owner, unless a process uses it or a running session is on it. Open idle sessions and unmerged worktrees keep an issue directory only until then. Once the issue is done, idle sessions do not keep it at all.

Last use is the newest modification time found in the directory and two levels below it, or the `.agentbench-last-used` marker the harness writes when a session is started on an issue directory.

## Never deleted

- a path that is not a direct child of the root, or a root that is `/`, the home folder or has fewer than two path parts
- a symlink, which is listed and never followed
- a directory a process uses: `CARGO_TARGET_DIR` in its environment, its working directory or an open file under it (read from `/proc`)
- the directory of a running or waiting session, and the shared directory of a project with a running session
- a directory owned by another user: it is listed under "needs you" with the exact `sudo rm -rf` command
- anything the planner marks keep, even under pressure

The check is repeated right before each delete.

## How a delete runs

The directory is renamed to `.trash-<time>-<name>` in the same directory, then removed on a background thread. Each removal (path, size, reason) is written to the store (`disk_removals`) and to the autopilot feed, for example `deleted build dir /mnt/data/cargo-target/gcad, 129 GB, idle 12 days, project shared`.

## Automatic sweep

`cargo_target_auto` is `always` (default), `pressure` or `off`. With `always`, a disk under the free space line switches to the pressure order.

- `pressure`: only when free space on the build disk is under `LOW_FREE_PERCENT` (10 percent of that disk). The sweep deletes the largest idle directory first and stops as soon as free space is back above the line plus the size of the largest shared directory, so one rebuild fits. A directory that is not yet past its idle time can be taken in this mode, but a live one never is.
- `always`: the policy tiers on the autopilot's ten minute sweep.
- `off`: no automatic deletes.

The disk is found with the same device resolver the host pressure monitor uses (`iodev`), and the report names it.

## Per project cap

`cargo_target_max_gb_per_project` (default none). A shared directory with no live use that is over the cap loses its `incremental` and `deps` entries older than the idle days first (shown as `trim`). If it is still over the cap after that, the whole directory goes.

## Sizes

`du` style sizes are measured on a worker thread and stored with a time in `disk_sizes`. The autopilot tick and the API never wait for them. A row shows `measuring` until its size is known, and `~` before a refresh.

## CLI and app

```
agentbench disk
agentbench disk sweep            # dry run, prints what it would delete and why
agentbench disk sweep --yes      # deletes
agentbench disk sweep --pressure # largest idle first until the line and one rebuild fit
```

`GET /api/disk` returns the inventory (capability `API_DISK`, API 36) and `POST /api/disk/sweep` takes `{"dry_run": true, "pressure": false}`; dry run is the default. Settings has a Disk panel with the same table and a Sweep now button that asks for confirmation. The autopilot status line shows `disk 222 GB free` when free space is under the line.

## Workers

Workers build with `CARGO_TARGET_DIR=<root>/<project>-<issue>` and must not invent other directory names. Directories a session names in its commands are registered against its issue when the session ends, so they are owned and reclaimed.
