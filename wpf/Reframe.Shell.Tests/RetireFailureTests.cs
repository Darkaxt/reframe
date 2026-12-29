using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What the helper answered in real failures (fixtures/history-failures) as the reason the user or a thread reads.</summary>
public sealed class RetireFailureTests : IDisposable
{
    readonly string home = Directory.CreateTempSubdirectory("reframe-retire-").FullName;

    public void Dispose() => Directory.Delete(home, recursive: true);

    const string Id = "6d4c6300-9f9c-4fe5-a76d-5091b6b1f11a";

    static JsonObject Recorded => JsonNode.Parse(File.ReadAllText(Path.Combine(TokenTestsRoot.Root, "fixtures", "history-failures", "claude.json")))!.AsObject();

    /// <param name="running">The processes that run, by their number.</param>
    RetireFailure Replay(string name, string action = "delete", params (int Pid, string Name)[] running)
    {
        var recorded = Recorded[name]!;
        var folder = Path.Combine(home, "operation");
        // As it stands in the text of a JSON answer, once read.
        string Here(string text) => text.Replace("{home}", home).Replace("{operation}", folder);
        var answer = recorded["answer"]!;
        var outcome = answer["result"]?["results"]?[0] ?? answer;
        var said = Here((string)outcome["error"]!);
        Directory.CreateDirectory(Path.Combine(home, "sessions"));
        // A file left behind by a process that is gone: it is never the reason any more.
        File.WriteAllText(Path.Combine(home, "sessions", "77.json"), "");
        if ((string?)recorded["sessionFile"] is { } text) File.WriteAllText(said[(said.IndexOf(": ", StringComparison.Ordinal) + 2)..], text);
        Directory.CreateDirectory(folder);
        File.Delete(Path.Combine(folder, "retirement.json"));
        if (recorded["receipt"] is { } receipt)
            File.WriteAllText(Path.Combine(folder, "retirement.json"),
                receipt.ToJsonString().Replace("{home}", home.Replace(@"\", @"\\")).Replace("{operation}", folder.Replace(@"\", @"\\")));
        var failure = RetireFailure.Of(said, action, (string?)outcome["code"], folder, pid => running.FirstOrDefault(p => p.Pid == pid).Name);
        Plain(failure);
        Assert.DoesNotContain("77.json", failure.Text);
        return failure;
    }

    static void Plain(RetireFailure failure)
    {
        foreach (var word in new[] { "Expecting", "codec", "attribute", "Errno", "WinError", "char 0", "registration", "Traceback", "Error:", "a new plan", "partial", "Reparse", "prune_index", "Unsupported", "{", "\n", "  " })
            Assert.DoesNotContain(word, failure.Text);
    }

    [Theory]
    [InlineData("session-file-empty")]
    [InlineData("session-file-cut")]
    [InlineData("session-file-not-text")]
    [InlineData("session-file-no-entry")]
    public void A_session_file_that_cannot_be_read_is_named_with_its_process(string name)
    {
        foreach (var action in new[] { "delete", "archive", "restore" })
        {
            var failure = Replay(name, action, (4242, "claude"));
            Assert.Equal(RetireProblem.SessionFile, failure.Problem);
            Assert.Contains(Path.Combine(home, "sessions", "4242.json"), failure.Text);
            Assert.Contains("nothing was changed", failure.Text);
            Assert.Contains("Process 4242 (claude) still runs", failure.Text);
        }
        // It ended between the helper's look and ours: the next try passes the file over.
        Assert.EndsWith("Its process has ended since: try again.", Replay(name).Text);
    }

    [Fact]
    public void A_session_file_in_the_way_for_another_reason_says_which()
    {
        var inside = Replay("session-file-of-a-dead-name-with-a-running-process-inside", "delete", (4242, "node"));
        Assert.Contains("999999.json", inside.Text);
        Assert.Contains("Process 4242 (node) still runs", inside.Text);
        Assert.Contains("copy.json cannot be read", Replay("session-file-without-a-number").Text);
        Assert.Contains("Its name says no process", Replay("session-file-without-a-number").Text);

        var both = Replay("session-file-contradictory", "delete", (4242, "claude"));
        Assert.Equal(RetireProblem.SessionFile, both.Problem);
        Assert.Contains("4242.json is named after one process and names another one inside", both.Text);
        Assert.Contains("nothing was changed. Process 4242 (claude) still runs", both.Text);
        Assert.EndsWith("ended since: try again.", Replay("session-file-contradictory").Text);

        var file = Path.Combine(Directory.CreateDirectory(Path.Combine(home, "sessions")).FullName, "999999.json");
        File.WriteAllText(file, "");
        using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.None))
            Assert.Contains(file + " cannot be read", Replay("session-file-held").Text);
        using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.None))
            Assert.Contains("Another program holds it open", Replay("session-file-held").Text);
    }

    [Fact]
    public void A_conversation_in_use_and_a_helper_that_does_not_fit_are_said_by_name()
    {
        Assert.Equal(RetireProblem.InUse, Replay("in-use").Problem);
        foreach (var name in new[] { "helper-hash", "helper-missing" }) Assert.Same(RetireFailure.NoHelper, Replay(name));
    }

    const string Whole = "Nothing was deleted.", LinesOnly = "Its lines in Claude Code's shared history are gone already; its own files are all still there.",
        StillThere = "The conversation itself is still there, but 3 of its 4 files and folders are deleted already.", Gone = "The conversation itself is deleted already; ";

    [Theory]
    [InlineData("file-held-delete", "delete", Id + ".jsonl", StillThere)]
    [InlineData("file-held-archive", "archive", Id + ".jsonl", StillThere)]
    [InlineData("file-held-before-zip", "archive", Id + ".jsonl", Whole)]
    [InlineData("file-held-after-the-history", "delete", "agent-1.jsonl", Gone + "3 of its 4")]
    [InlineData("shared-index-held", "delete", "or Claude Code's shared history,", Whole)]
    [InlineData("second-index-held", "delete", "sessions-index.json", LinesOnly)]
    [InlineData("second-index-held-archive", "archive", "sessions-index.json", LinesOnly)]
    public void A_held_file_is_named_and_what_is_gone_already_is_said(string name, string action, string file, string gone)
    {
        var failure = Replay(name, action);
        Assert.Equal(RetireProblem.FileHeld, failure.Problem);
        Assert.Contains($"{file} is held open by another program", failure.Text);
        Assert.Contains(gone, failure.Text);
        Assert.Equal(action == "archive" && gone != Whole, failure.Text.Contains("Its complete ZIP was made and checked before that, and is kept."));
    }

    [Theory]
    [InlineData("second-index-damaged", "sessions-index.json is damaged or has a form that is not known.", LinesOnly)]
    [InlineData("second-index-other-format", "sessions-index.json is damaged or has a form that is not known.", LinesOnly)]
    [InlineData("changed-in-between", "agent-1.jsonl changed while the conversation was being deleted", Gone + "3 of its 4")]
    [InlineData("new-file-in-between", "Something new came into the folder ", Gone + "2 of its 4")]
    [InlineData("member-error", "agent-1.jsonl could not be deleted", Gone + "3 of its 4")]
    [InlineData("member-error-archive", "agent-1.jsonl could not be deleted", Gone + "3 of its 4")]
    public void A_deletion_that_did_not_get_through_says_why_and_what_is_gone(string name, string why, string gone)
    {
        var failure = Replay(name, name.EndsWith("archive") ? "archive" : "delete");
        Assert.Equal(RetireProblem.Other, failure.Problem);
        Assert.Contains(why, failure.Text);
        Assert.Contains(gone, failure.Text);
        Assert.Equal(name.EndsWith("archive"), failure.Text.Contains("ZIP"));
        // Without its receipt nothing is claimed.
        Directory.Delete(Path.Combine(home, "operation"), recursive: true);
        var bare = RetireFailure.Of("Deletion is partial; exact residual receipt retained at x", "delete", null, Path.Combine(home, "operation"));
        Assert.Contains("only partly deleted, and it is not known what stopped it", bare.Text);
    }

    [Fact]
    public void Anything_else_is_said_in_plain_words_too()
    {
        // #971. The helper reads the shared history before it changes anything.
        var damaged = Replay("shared-index-damaged");
        Assert.Equal(RetireProblem.Other, damaged.Problem);
        Assert.Contains("history.jsonl", damaged.Text);
        Assert.Contains("The conversation is unchanged.", damaged.Text);
        Assert.Contains("files may be back already", Replay("shared-index-damaged", "restore").Text);
        Assert.StartsWith("The conversation changed while it was being archived", Replay("changed-since", "archive").Text);
        Assert.Contains("no history file of this conversation", Replay("no-conversation").Text);
        // The helper's other refusals, all from before it changes anything.
        foreach (var (said, part) in new[]
                 {
                     ("A Claude/Node process cannot be inspected; preserve selected histories", "does not let Reframe look at, so"),
                     (@"Cannot list directory: C:\h\sessions", @"look at C:\h\sessions, so nothing was changed"),
                     (@"Cannot inspect path metadata: C:\h\projects\p", @"look at C:\h\projects\p, so nothing was changed"),
                     ("Unexpected blank/shared history format; index preserved", "The conversation is unchanged."),
                 })
        {
            var failure = RetireFailure.Of(said, "delete");
            Plain(failure);
            Assert.Contains(part, failure.Text, StringComparison.OrdinalIgnoreCase);
        }
        const string traceback = "Chat operation failed; originals/recovery receipts are kept. Traceback:\n  File \"x.py\", line 3\n";
        foreach (var said in new[] { traceback + "MemoryError: no room\n", traceback + "json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)\n", "KeyError: 'sessionId'", "[Errno 28] No space left on device", "", null })
        {
            var unknown = RetireFailure.Of(said, "restore");
            Plain(unknown);
            Assert.StartsWith("The conversation could not be restored: ", unknown.Text);
            Assert.EndsWith("in Reframe's log.", unknown.Text);
        }
        Assert.Equal(RetireProblem.TimeLimit, RetireFailure.Of("Command 'x' timed out after 30 seconds", "delete").Problem);
        Assert.DoesNotContain("helper", RetireFailure.Of("the pty host connection closed", "delete", "unavailable").Text);
        // The same again, in another folder and for another id, is the same reason.
        Assert.Equal(RetireFailure.Of(@"Cannot list directory: D:\ops\1a", "delete").Key, RetireFailure.Of(@"Cannot list directory: D:\ops\2b", "delete").Key);
    }

    [Fact]
    public void No_recorded_answer_is_shown_as_it_came()
    {
        foreach (var (name, recorded) in Recorded)
        {
            var answer = recorded!["answer"]!;
            Assert.DoesNotContain((string)(answer["result"]?["results"]?[0] ?? answer)["error"]!, Replay(name).Text);
        }
    }

    [Fact]
    public void A_gemini_file_that_is_held_says_the_same()
    {
        const string id = "0c9dd5e1-7e58-4747-ba6d-40895e3db25c";
        var file = Path.Combine(Directory.CreateDirectory(Path.Combine(home, "conversations")).FullName, id + ".db");
        File.WriteAllText(file, "x");
        using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            var failure = Antigravity.DeleteConversation(id, home)!;
            Assert.Equal(RetireProblem.FileHeld, failure.Problem);
            Assert.Contains(file, failure.Text);
        }
        Assert.Null(Antigravity.DeleteConversation(id, home));
    }

    [Fact]
    public void The_thread_that_asked_is_told_how_many_went_and_why_the_others_did_not()
    {
        ChatBatchEntry Failed(string name) => new(name, name, "failed", RetireFailure.NoHelper.Text, RetireFailure.NoHelper);
        Assert.Equal("deleted 1 thread(s)", ChatHistory.CloseOutcome("delete", [new("a", "A", "completed")]));
        Assert.Equal($"archived 1 thread(s); not archived: \"B\", \"C\": {RetireFailure.NoHelper.Text}; \"D\": Cancelled; unchanged.",
            ChatHistory.CloseOutcome("archive", [new("a", "A", "completed"), Failed("B"), Failed("C"), new("d", "D", "skipped", "Cancelled; unchanged.")]));
    }

    [Fact]
    public void The_user_is_told_once_after_the_third_failure_also_over_a_restart()
    {
        var file = Path.Combine(home, "undeleted-runs.json");
        var session = Replay("session-file-empty", "delete", (4242, "claude"));
        // Each line is Reframe started anew.
        UndeletedRuns Started() => new(file);
        Assert.False(Started().Failed("r1", "Nightly", session, 1).Tell);
        Assert.False(Started().Failed("r1", "Nightly", session, 2).Tell);
        Assert.Empty(Started().Shown);
        var (run, tell) = Started().Failed("r1", "Nightly", session, 3);
        Assert.True(tell);
        Assert.Contains("“Nightly”", run.Message);
        Assert.Contains("3 times in a row. Claude Code's session file", run.Message);
        Assert.False(Started().Failed("r1", "Nightly", session, 4).Tell);
        Assert.Equal((4, 3L), (Started().Shown.Single().Failures, Started().Shown.Single().Since));
        // Dismissed: it stays away for this reason, and another reason is told once.
        Started().Dismiss("r1");
        Assert.False(Started().Failed("r1", "Nightly", session, 5).Tell);
        Assert.Empty(Started().Shown);
        Assert.True(Started().Failed("r1", "Nightly", RetireFailure.NoHelper, 6).Tell);
        Assert.False(Started().Failed("r1", "Nightly", session, 7).Tell);
        Assert.Single(Started().Shown);
        // Another thread counts by itself, and one that is gone starts anew.
        Assert.False(Started().Failed("r2", "Weekly", session, 8).Tell);
        Assert.True(Started().Over("r1"));
        Assert.Empty(Started().Shown);
        Assert.False(Started().Failed("r1", "Nightly", session, 9).Tell);
        Started().Over("r1");
        Started().Over("r2");
        Assert.False(File.Exists(file));
    }

    [Fact]
    public void Its_warning_has_no_process_to_end()
    {
        var warning = MonitorWarning.Of(new UndeletedRun("r1", "Nightly", 3, "Why.", ["x"], 5));
        Assert.Equal(("Not deleted", false, "r1", 5L), (warning.Title, warning.OfProcess, warning.SessionId, warning.Since));
        Assert.Contains("Why. Reframe tries again every hour.", warning.Message);
    }
}
