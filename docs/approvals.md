# Approvals

A decision with consequences reaches the user as a typed approval, not as the free text question that `ask_user` uses. The user can tell at a glance what will happen, and the answer is one of a fixed set of buttons.

## Kinds

| kind | raised by | risk |
|---|---|---|
| `restart_server` | `restart_server` | severe |
| `risky_action` with `action` | `risky_action`: deploy, prod_data, external_messages, publish, spend_money | publish and spend_money are severe, the rest high |
| `merge_branch` | `merge_branch` below its level | high |
| `start_in_other_project` | `start_session` naming another project | normal |
| `set_automation` | `set_automation` raising a level, switching a risky action on or setting a deploy command | high |
| `other` | any other gated tool | normal |

## Facts

The server computes the facts. The agent supplies only `reason`, shown as the agent's words.

- Restart: turns parked (count and a list of session titles with their projects), drain limit, version now, version after when a new binary is installed.
- Risky action: project, action, project level, whether the action is switched on, the exact command (the project's deploy command for a deploy), where it runs.
- Merge: branch, head commit, the changed files and totals, and the verdict that allows it.
- Start in another project: where it was asked from, the project and its path, the agent.

## Choices

`Allow once`, `Allow for this session` (only where the tool has a scope: raising the level, or always allowing a project), `Deny`, and `Deny and tell the agent why`. Free text is accepted only on the last one. A restart, a deploy, a publish or a spend has no session scope.

## Transcript

`Entry::Approval { id, approval, decision, at }`. `decision` holds the choice, the reason, who decided and when. Older transcripts with `Entry::Question` still read.

## API

`API_APPROVALS` is 33. `GET /api/approvals` lists the open ones. `POST /api/approvals/{id}` takes `{ "choice": index, "reason": "" }`. A decision made in one client removes the approval from the list, so every other client sees it close. `POST /api/sessions/{id}/answer` is refused for an approval, and an unknown answer from an older caller never allows anything.

The older `approve_action` tool still works for existing callers.

## Adding a risky tool

1. Build an `Approval` in `crates/server/src/approvals.rs` with the facts the server can read, never the agent's own description.
2. Pick its `Risk` and its choices. Add `with_session` only when the tool can grant a scope.
3. Return it from the tool as the `approval` field of the proposal detail (see `proposal_of` in `tools.rs`).
4. Add a case to the test that every approval tool emits a typed approval.

## Clients

Desktop and phone draw the card in `crates/agent-ui/src/approval.rs`, pinned above the composer, with a coloured edge by risk. Enter confirms only a non deny primary, Escape denies. The TUI shows the card in the transcript and takes `y` to allow and `n` to deny.
