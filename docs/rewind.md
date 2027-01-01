# Rewind

Rewind removes a message of yours and everything after it from the chat and from what the model sees, and nothing runs. Edit and resend does the same and then sends your new text as a fresh message.

## API

`POST /api/sessions/{id}/rewind` with `{ "message_id", "text"?, "attachments"?, "keep_attachments"? }`, answering `{ "rewound": n }`, the number of rows removed. `API_REWIND_REMOVES` (54) is the capability. `AgentInfo.rewinds` tells a client which agents can do it.

Refused with 409 while a turn runs ("stop it before rewinding"), when the session's node is offline, and for a message that is not a plain user message ("only a user message of this session can be rewound to"). A message of another session is a 404.

## What is kept

The removed rows are marked in the `messages.rewound` column and no reader returns them. `Session.history_rev` rises so that clients drop their copies. Files, commands and commits are never reverted. Resetting the worktree is left out: no commit marker exists per message, and a safe reset would need a second confirmation, a dirty file list and a check that no other session shares the tree.

## Summaries

A summary after the rewind point is removed with the rest. A rewind point before an earlier summary is allowed too: the summary goes and the messages up to the point replay in full. If they no longer fit the context window, the normal compaction runs on the next turn.

## Which sessions can rewind

| Session | Rewind | Why |
|---|---|---|
| Native agent | yes | history is rebuilt from the stored wire rows; the prefix cache breaks once at the point |
| Supervisor chat | yes, when idle | open items from the removed messages are closed; `/clear` closes all open user items |
| CLI wrapper agents that resume their own session | no | they hold the conversation themselves; the action is disabled with the reason "this agent carries its own conversation" |
| Sessions on an offline node | no | disabled as "the node this session runs on is offline" |
| Sessions on an online node | yes | same as native |
| Standalone TUI chats | no | no server to hold the rows |

A replay of the kept messages as a context block for wrapper agents was not built: they report `rewinds: false`.

## Audit

Each rewind writes an autopilot feed line and, for a session tied to an issue, a comment with the session, message id, the number of removed rows and the old text. A rewind counts as a user driven turn, so no judge request goes out for it.
