# How archiving and deleting a conversation fails

`claude.json` has what `maintenance/history_backend.py` answered with the thread-cleanup helper whose SHA-256 begins
`efb0f701e7ef` (it names a session file it cannot read, and passes one over whose process is gone), one case each, recorded
on 30 December 2026 with invented conversations in a home of their own. `{home}` and `{operation}` stand for the folders,
4242 for the process that ran, 999999 for one that did not; the conversation has one id everywhere. The answers of the
helper before it are not kept: that one goes with the release that brought it.

- `answer`: the whole answer of the `prepare` or `retire` job. An error at its top means that the job failed for every
  conversation in it; else each conversation has its own under `results`.
- `receipt`: the `retirement.json` the job left in the operation's folder: what is deleted (`members`, `indexes`) and what
  went wrong after the first change (`post_delete_errors`).
- `sessionFile`: what the file in `sessions` had in it that the answer names.

The files were held, damaged or changed for real. In `changed-in-between` and `new-file-in-between` that was done right
before the helper deleted the member, and in the two `member-error` cases the deletion of one member was made to raise.

`RetireFailureTests.cs` replays them: each has to come out as a reason in plain words that says what is gone already.
