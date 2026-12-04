# Rewind

Rewind lets you pick an earlier message of yours, optionally reword it, and carry on from there. Everything after it leaves what the model sees but stays in the transcript.

## API

`POST /api/sessions/{id}/rewind` with `{ "message_id", "text"?, "attachments"? }`, answering `{ "rewound": n }`. `API_REWIND` (29) is the capability. `AgentInfo.rewinds` tells a client which agents can do it.

Refused with 409 while a turn runs ("stop it before rewinding"), when the session's node is offline, and for a message that is not a plain user message ("only a user message of this session can be rewound to"). A message of another session is a 404.

## What is kept

Nothing is deleted. The `messages.rewound` column marks the point row `head` and every later row `open`. The model's history is built from the rows that are not `open`, so a second rewind, or a rewind of an earlier point, works: the old run is released and the marker moves. The app and TUI fold each run under "rewound, N messages" and expand on a click.

A notice row says "Edits and commands after this point were not undone." Files, commands and commits are never reverted. Resetting the worktree is left out: no commit marker exists per message, and a safe reset would need a second confirmation, a dirty file list and a check that no other session shares the tree.

## Summaries

A summary after the rewind point is rewound with the rest, and the messages before it are used as they were. A rewind point before an earlier summary is allowed too: the rows the summary replaced were never deleted, so the summary is rewound and the original messages up to the point replay in full. If they no longer fit the context window, the normal compaction runs on the next turn.

## Which sessions can rewind

| Session | Rewind | Why |
|---|---|---|
| Native agent | yes | history is rebuilt from the stored wire rows; the prefix cache breaks once at the point |
| Supervisor chat | yes, when idle | open items delivered after the point are closed, so the ledger matches the kept messages |
| CLI wrapper agents that resume their own session | no | they hold the conversation themselves; the action is disabled with the reason "this agent carries its own conversation" |
| Sessions on an offline node | no | disabled as "the node this session runs on is offline" |
| Sessions on an online node | yes | same as native |
| Standalone TUI chats | no | no server to hold the rows |

A replay of the kept messages as a context block for wrapper agents was not built: they report `rewinds: false`.

## Audit

Each rewind writes an autopilot feed line and, for a session tied to an issue, a comment with the session, message id, the number of rewound messages and the old text. A rewind counts as a user driven turn, so no judge request goes out for it.
