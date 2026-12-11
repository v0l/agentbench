# Chat view and search

## The view filter

A chat has three views, kept per chat on each client and never stored in the transcript:

| View | Shows |
|---|---|
| everything | all entries (the default) |
| text and tools | hides thinking |
| text only | hides thinking and tool calls |

A hidden stretch is replaced by one thin line, for example `2 tool calls hidden`. Click it to open that run, click again to fold it. User messages, assistant text, questions, approvals, summaries, sections and files are never hidden.

Switching the view keeps the reader on the same message. If that message is now inside a hidden run, the reader lands on the run's line. A reader at the bottom keeps following new messages.

Keys: `t` cycles the view in the desktop window (when no text field has focus) and in the terminal client (when scrolled up with an empty composer, or `ctrl+t` any time). On a phone the `all`, `no think` or `text` key in the chat header does the same.

## Search

`Ctrl+F`, or the `find` key in the chat header, opens a search box. It matches case insensitively over user and assistant text, questions, approvals and tool names. Tool input and output are searched only in the everything view. Matches are outlined, the box shows `n of m`, `Enter` and `Shift+Enter` step through them, and a match inside a hidden run opens that run. `Esc` closes the box. In the terminal client `/` or `ctrl+f` opens it, `enter` steps forward and `shift+tab` back.

The `all` key in the search box searches every chat of the project on the server. The results list the chat, a snippet and the time, and a click opens that chat at that message.

## The endpoint

`GET /api/search?q=text&project=ID` returns `{query, hits: [{session_id, message_id, title, snippet, at}], scanned, ms, more}`, newest chats first, at most 200 hits. `project` is optional. API 34 (`API_SEARCH`); older servers have no such route and the app hides the `all` key.

The server scans the stored messages of each chat in a blocking task. On 20,001 messages with about 1 KB of text each and 7 KB tool outputs the scan took 68 ms in an optimised test build, so there is no index.

## Slash commands

A slash command a chat runs on the server (`/stop`, `/compact`, `/clear`, `/model`, `/thinking`, `/title`) is a message you sent. When the server accepts it, it stores your command as a user row carrying the message's client id, runs it, and adds its notice. The row is what turns the outbox copy from sent to delivered, so a command ends with two ticks like any other message.

A refused command (`/clear` or `/compact` while the agent runs, a bad `/thinking` value, `/title` with no title model) stores nothing and answers with an error. The window shows the message as failed with the server's reason and a retry key, and the client id stays free, so a retry after the cause is gone runs the command once. `/new`, `/close` and `/stop` typed in the window are handled there and never enter the outbox.
