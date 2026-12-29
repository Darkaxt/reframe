# How turns end

`claude.json` has the order and times of what Claude Code 2.1.358 told at the ends of its turns: its hooks as they came, and the status in its registry entry with `statusUpdatedAt`. It was recorded with the real client, in a configuration folder of its own, against a small server of our own that answered with the errors. Ids, prompts and answers are made up. `rust/reframe-sessions/src/turn_ends.rs` plays it with the registry read at every moment of a second.

- `queued`: a message typed in while a turn runs. Its prompt hook comes at once; when the client takes it after the `Stop`, only the registry entry tells.
- `queuedBehindError`: the same, but the running turn fails. The entry is `busy` again before the `StopFailure` hook comes.
- `signInLost`, `serverError`, `limit`: a turn that ends in an error. `StopFailure` comes, and no `Stop`.
- `retried`: two errors that the client tried again by itself. Nothing tells of them.
- `helperFails`: an agent the turn started fails. Its `StopFailure` has an `agent_id`; the turn goes on.
- `interrupted`: no hook at all.

`told.json` has what the host tells of `queued` and `queuedBehindError`, with the registry read on each full second (`at` in ms from the start): each change of the status, and what is announced with it. `turn_ends.rs` checks that the host tells exactly that; `wpf/Reframe.Shell.Tests/DoneNoticesTests.cs` counts the notices the user gets from it.
