# The supervisor ledger

The ledger keeps the open items of the supervisor chat: user messages, judge requests, check ins, questions, idle projects and a dirty main checkout. The supervisor is reminded of each open item until it closes it.

## Who owns a question or a judge request

An item for a session belongs to the owner of that session.

- A session the supervisor started and still parents belongs to the supervisor. Its question and its judge request are open items, closed by `answer_session`, `escalate_question` or `judge_session`.
- A session the user drives belongs to the user. That means a session released or taken over, one with another parent, or one the user typed into after the item arrived. Its question stays in the user's apps and never becomes a supervisor item. An item that was already open is closed with the action `user_owned` the next time the ledger is swept.
- A question the user answers in the session is closed by that answer.
- A judge request for a session the user wrote to after the supervisor's last involvement is not delivered.

## A refused closing call

`answer_session`, `escalate_question`, `judge_session` and `send_message` refuse a session the supervisor does not parent or the user is driving. A refusal closes the item for that session with the action `refused`, so it cannot be asked again and again.
