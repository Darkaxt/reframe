# Provider format contracts

These are hand-written, synthetic inputs. They contain no captured values. The shapes come from Reframe's readers, bounded samples of local transcripts, and a local agy SessionStart capture. Hook variants and transcript records not seen in those samples are based on the readers and their existing tests.

The installed clients used for this baseline were Claude Code 2.1.336 and Antigravity CLI (agy) 1.5.25. The file tools of agy's PreToolUse (`PreToolUse-write_file.json`, `PreToolUse-edit_file*.json`) have the field names of agy 1.6.4; a relative `Path` was not seen from it. When checking a new client, compare its actual field names, types and nesting with these fixtures, update the synthetic examples and readers as needed, and update the version list in `wpf/Reframe.Shell.Core/ProviderFormats.cs`. Do not add a real transcript or hook capture. CI runs the real readers against this checkout; it does not run provider CLIs or discover changes in a new upstream version on its own.

`agy/brain/` mirrors the CLI's on-disk layout so the same fixture can exercise transcript lookup, the parent marker in the first line, and the transcript reader. Reframe uses the Stop event, `fullyIdle`, and `error`, not `terminationReason`, to decide what happened; a reason that names a cancelled, failed or cut-off turn only keeps the stage reminder away.
