# Time per phase

Every session row in `issue_work` keeps phase times worked out from the stored messages alone, by `phase_times` in `crates/server/src/phases.rs`. Nothing else is instrumented.

Each gap between two rows is charged to the row before it, the tool or model step that was running.

- Planning: the start of the session to the first edit tool call. The edit tools are listed once, in `EDIT_TOOLS`: edit_file, write_file, replace_in_files, save_file, Edit, Write, MultiEdit, NotebookEdit.
- Working: the first edit to the end. It is split into model (assistant and thinking rows), edits, reads (read_file, search_files, code_find, code_outline, list_files, code_diagnostics), build and test (bash with cargo, nextest, clippy, gradle, bun, npm, make, pytest or go test), other shell, and other tools.
- Review wait: the gap from the last row of a turn to the next user message, which is the judge, followup or user round trip.
- Provider wait: a gap after a warning or notice that says quota exhausted, rate limit, provider unreachable, the stream broke, retrying or resumes at. An open wait runs to now.
- Harness wait: a gap after a restart or node lost notice.

Active time leaves out provider wait and harness wait. The old figure stays visible as elapsed.

The phase times come as `phases` in the work record of `GET /api/issues/ID/work`, from API 40 (`API_WORK_PHASES`). Older servers send no phases and the app shows no phase line.

Totals are written when a session's status changes, so a turn end and a restart both refresh them. The columns stay in `issue_work` when a session is deleted, so the totals outlive the messages.

`agentbench issue work --recompute [--all]` rebuilds the columns for rows that still have messages (`--all` also rows already filled). Rows whose session was deleted are counted and left as recorded.

Slow planning compares an issue's planning time with the median of the project's completed issues, plus the interquartile range. With fewer than 8 completed issues it says too few.

While a session waits on the model route, the autopilot says once "N sessions waiting on the model route until HH:MM" and tells the supervisor once per episode (kind provider_stall). Nothing switches models by itself. The stuck check leaves provider and harness wait out of a session's quiet time.
