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
