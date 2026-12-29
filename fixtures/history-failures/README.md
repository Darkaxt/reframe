# How archiving and deleting a conversation fails

`claude.json` has what `maintenance/history_backend.py` answered with the installed thread-cleanup helper, one case each,
recorded in December 2026 with invented conversations in a home of their own. `{home}` and `{operation}` stand for the
folders, the conversation has one id everywhere.

- `answer`: the whole answer of the `prepare` or `retire` job. An error at its top means that the job failed for every
  conversation in it; else each conversation has its own under `results`.
- `receipt`: the `retirement.json` the job left in the operation's folder, where it got that far.
- `sessionFile` (`sessionFileBytes`): what the unreadable file in `sessions` had in it.

`RetireFailureTests.cs` replays them: each has to come out as a reason in plain words.
