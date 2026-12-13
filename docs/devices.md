# Shared devices

Some hardware has one copy for the whole project: a TV, a Pi. Two workers installing on it at once overwrite each other and the user tests the wrong build. A project lists its shared devices, and a session takes a lease on one before it touches it.

## Set up

Name each device and the regular expression for the commands that touch it:

```
agentbench projects set-devices <project> 'tv=webos-install\.sh|webos-remove\.sh|nc\s+10\.100\.6\.13' 'pi=ssh pi@10\.0\.0\.5'
agentbench projects set-devices <project> none
```

## Use

A session uses its own `AGENTBENCH_SESSION`:

```
agentbench device acquire tv "install build 123"
agentbench device status [tv]
agentbench device release tv
agentbench device steal tv "why"
```

Acquire is refused while a live session holds the device, and the refusal names the holder's title and issue. Exit code 3 means held by someone else.

## When a lease ends

A lease is only about its holder session. It is released when the session stops, fails or is closed, and a lease whose holder is stopped, failed or gone is stale: the next acquire takes it. `steal` does the same as acquire and exists for the old `tv-lock steal` habit. There is no time limit.

## The guard

A bash command that matches a device pattern is refused unless the session holds the lease. The refusal names the holder. A command with `--dry-run` is allowed. The same check runs for commands sent through a node proxy and for `check_guard`.

## Where it shows

The supervisor automation summary has one line per held device with holder and age. The project page in the app lists each device as free or held, and the overview carries the leases (`API_DEVICES`).

## tv-lock

`scripts/tv-lock` is a thin wrapper over `agentbench device ... tv` kept so the old command works. Copy it to `~/.agents/bin/tv-lock`, set the project's `tv` device, then drop the `tv-needs-the-lease` rule from `guards.toml`, since the harness guard replaces it.
