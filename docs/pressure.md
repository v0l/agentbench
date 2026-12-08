# Host pressure

The autopilot halves its worker cap when the host is stalled for a sustained time, and tells running workers to hold heavy builds.

## What counts

Memory stalls come from the kernel's `/proc/pressure/memory`. Io stalls are not taken from `/proc/pressure/io`, which counts every disk on the host. They come from the busy time (`io_ticks` in `/proc/diskstats`) of the disks the harness itself depends on:

- every worktree path of the primary
- the cargo target root (`cargo_target_root`)
- the temp dir and the swap device
- the agentbench home and data folders

Each path is resolved to its device through `/proc/self/mountinfo` and `/sys/dev/block`. Partitions map to their whole disk, device mapper and md map to their member disks, and a ZFS dataset maps to its pool, whose members come from `zpool status`. The worst busy percentage of those devices over 10 and 60 seconds is the io stall.

The line is the same as for the other stalls: the larger of 5 percent and this host's own 95th percentile over its history. The history key is `io_workers`, separate from the old system wide `io` key, so the first day has no history and uses the 5 percent rule.

## What is ignored

Any mounted disk or pool that none of those paths live on, for example a data pool read by a program the user runs. Its busy time never moves the cap and never triggers the pause notice. It is shown instead as:

```
ignored: /core (not used by workers), io busy on core 99 percent
```

The system wide `/proc/pressure/io` stays in the readings (`io_some10`) for display, and is only used when no device could be resolved.

## Where to see it

`agentbench status` lists each device with its mount points and busy percentage, marks ignored ones, and prints the ignored note. The autopilot status line in the app shows the same note. When a counted device is stalled the reason names it, for example `io stall 90 percent on nvme1n1 (/mnt/data and /tmp)`.

## Who causes it

Every worker session has its own cgroup slice, `agentbench-workers-<session id>.slice`. Every 10 seconds the server finds the slice directory once with `systemctl --user show -p ControlGroup` and reads, per session: `memory.current`, `memory.swap.current`, `memory.peak`, `io.stat` (read and written bytes over all devices), `cpu.stat` (`usage_usec`) and the slice's own `memory.pressure`, `io.pressure` and `cpu.pressure` (some avg10). Io and cpu are rates between two samples. A slice without the io controller gets the summed `/proc/<pid>/io` of its own processes instead.

The host side comes from `/proc/meminfo`, `/proc/stat` and the disk byte rate. Every process outside our slices is read from `/proc` and grouped by name, so the user's model server, browsers and builds are named too. Processes inside a session slice count for that session, never as a separate culprit.

A contributor's share is a plain ratio of its use to the host's use in that area:

- memory: `memory.current` plus swap, over the host's used memory plus used swap
- swap: its swap over the host's used swap
- io: its bytes per second over the host's total bytes per second
- cpu: its cores busy over the host's core count

Each area lists the top three by share, sessions and processes together. A session below the third is not named. `ours` is the summed share of all our sessions in that area. When the first name is a process, the reason says so with `not ours` and the pid, and adds how much our sessions explain, for example `memory: glm-server (pid 4242, not ours) 25G of 48G used, our sessions 3%`.

## Areas

`HostPressure.areas` (api 37) has one entry for cpu, memory, io and swap, each with `level` (0 to 1), `state`, a short `text`, `of` (the host total), `ours` and `top`. The level is the PSI some avg10 for cpu, memory and io (the busiest counted disk for io) and the fill of swap. The state is `pressure` or `critical` exactly when the monitor already holds that stall or critical hit, so the history based line and the 5 percent floor are unchanged. Nothing new is a threshold. The disk bar in the apps appears when the existing low disk sample is flagged.

`reason` stays and is now short and names the top contributor of the worst area, for example `memory: session #2043 Basalt comparison 14G of 41G used`. The old stall sentence is in `reason_detail`. A server without areas leaves both unchanged and the apps show the old sentence.

## Telling workers

The pause message starts with a sentence for that session. The largest contributor of an area at pressure is told `You are the largest contributor to the host memory pressure: finish or reduce your own heavy run.` Others are told `The host is busy on memory because of session #2043 ..., not you.` The autopilot activity line names the contributor too. Each node worker still gets its own node's reading.

## The widget

Desktop and phone show `running 2 of 4` and one thin bar per area, labelled, with a short right hand text and the colour of its state (cyan ok, amber pressure, red critical). An area that is not ok shows its top contributor under the bar (`#2043 14G`). Clicking a bar lists the top contributors with share, title, project, detail and an `open` key for sessions. The ignored device note stays on its own elided line.

- wide: all bars in one row
- narrow: two bars per row
- too narrow for two bars: one dot per area and the text of the worst area only

The TUI shows `cpu ▇▇▁▁  mem ▇▇▇▇  io ▇▁▁▁  swap ▇▇▁▁` under the title, the culprit of the worst area below it, and `ctrl+p` lists the top contributors.
