# Replies

Any message in a chat can be replied to. A reply is a message with a `reply` field: the id it answers (`to`), a status, and for `logged` the issue number. The old questions answered log is replaced by this: what is still open is worked out from the messages.

## Statuses

| status | meaning | closes the message |
|---|---|---|
| answered | the reply is the answer | yes |
| logged | an issue was filed, `issue` carries its number | yes |
| declined | it will not be done | yes |
| later | put off, `due` may carry a time | no |

A status this client does not know (a newer server added one) decodes as `unknown`, shows as `replied` and counts as closing. An old client therefore closes a message the newer server would keep open. That is the safe side: nothing is left open forever by a client that cannot show why.

## What is open

A message is open when all of these hold:

- It is a typed user message (no `from` source), not a system message.
- It is not a bare acknowledgement. `ok`, `thanks`, `got it`, `yes`, `no`, `lgtm` and similar, with or without punctuation, and an empty text, never need a reply. A message with an attachment always does.
- It has no reply of its own, and no reply with a closing status points at it.
- No plain assistant text was said after it. This keeps the rule the old detector had: a spoken answer closes the ask.
- It was not marked done by hand.

A reply to a reply works the same way: the reply is itself a message and can be answered. A `later` reply keeps its target open whatever is said after it, until a closing reply arrives.

Only messages newer than the cutoff count for nudges and the idle check. The cutoff is the newest message id when the server first migrated, stored in the `reply_cutoff` setting, so the thousands of old supervisor messages never show up as open.

## Sending a reply

A user: `POST /api/sessions/{id}/messages` with `reply_to` set to a message id of that session. An unknown id is a 400. The sent message is stored with an `answered` reply to that id.

The supervisor chat agent: the `reply_to` tool, `reply_to(message_id, text, status, issue)`. The message must be in the calling chat. `logged` needs `issue`. The text is stored as an assistant message carrying the reply.

## Nudges

When a supervisor turn ends with open messages, one nudge is added: "You have N open messages: reply_to each with answered, logged or declined." It fires once for the same set of open messages. The autopilot idle message also states how many are open.

A worker's `ask_user` questions are separate. They have their own approval widget, and a typed answer to one is a reply to that message.

## Migration

On first start with this version, every answered user row of the old `supervisor_log` table is matched to its message by text and time and gets a reply with status `answered`. Running it again changes nothing. The old table is still written and still served by `/api/supervisor-log` for one release, but the app no longer shows the answered list.

## Interfaces

Desktop: a reply key on each message, a quoted chip above the composer that can be cancelled, a marker on open messages and a count in the panel header that opens the list of open messages. Phone: the list is a sheet. TUI: the key `r` replies to the selected message. Android: long press.
