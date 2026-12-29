using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What the helper answered in real failures (fixtures/history-failures) as the reason the user or a thread reads.</summary>
public sealed class RetireFailureTests : IDisposable
{
    readonly string home = Directory.CreateTempSubdirectory("reframe-retire-").FullName;

    public void Dispose() => Directory.Delete(home, recursive: true);

    RetireFailure Replay(string name, string action = "delete", string? running = null, string file = "4242.json")
    {
        var recorded = JsonNode.Parse(File.ReadAllText(Path.Combine(TokenTestsRoot.Root, "fixtures", "history-failures", "claude.json")))![name]!;
        var sessions = Directory.CreateDirectory(Path.Combine(home, "sessions")).FullName;
        File.WriteAllText(Path.Combine(sessions, "77.json"), """{"pid":77,"sessionId":"x"}""");
        if ((string?)recorded["sessionFile"] is { } text) File.WriteAllText(Path.Combine(sessions, file), text);
        if (recorded["sessionFileBytes"] is JsonArray bytes) File.WriteAllBytes(Path.Combine(sessions, file), [.. bytes.Select(b => (byte)(int)b!)]);
        var operation = Directory.CreateDirectory(Path.Combine(home, "operation")).FullName;
        if (recorded["receipt"] is { } receipt) File.WriteAllText(Path.Combine(operation, "retirement.json"), receipt.ToJsonString());
        var answer = recorded["answer"]!;
        var outcome = answer["result"]?["results"]?[0] ?? answer;
        return RetireFailure.Of(((string)outcome["error"]!).Replace("{home}", home).Replace("{operation}", operation), action, home,
            (string?)outcome["code"], operation, _ => running);
    }

    static void Plain(RetireFailure failure)
    {
        foreach (var word in new[] { "Expecting", "codec", "attribute", "Errno", "WinError", "char 0", "receipt", "registration", "Traceback", "Error:", "a new plan", "\n" })
            Assert.DoesNotContain(word, failure.Text);
    }

    [Theory]
    [InlineData("session-file-empty")]
    [InlineData("session-file-cut-of-a-running-process")]
    [InlineData("session-file-not-text")]
    [InlineData("session-file-no-entry")]
    public void A_session_file_that_cannot_be_read_is_named_with_its_process(string name)
    {
        var failure = Replay(name);
        Plain(failure);
        Assert.Equal(RetireProblem.SessionFile, failure.Problem);
        Assert.Contains(Path.Combine(home, "sessions", "4242.json"), failure.Text);
        Assert.Contains("No process 4242 runs", failure.Text);
        Assert.DoesNotContain("77.json", failure.Text);
        Assert.Contains("Process 4242 (claude) still runs", Replay(name, "archive", running: "claude").Text);
    }

    [Fact]
    public void A_session_file_the_helper_names_itself_is_taken_from_its_words()
    {
        var failure = Replay("session-file-held");
        Plain(failure);
        Assert.Equal(RetireProblem.SessionFile, failure.Problem);
        Assert.Contains(Path.Combine(home, "sessions", "999999.json"), failure.Text);
    }

    [Fact]
    public void A_conversation_in_use_a_held_file_and_a_helper_that_does_not_fit_are_said_by_name()
    {
        Assert.Equal(RetireProblem.InUse, Replay("in-use").Problem);
        foreach (var name in new[] { "helper-hash", "helper-missing" }) Assert.Same(RetireFailure.NoHelper, Replay(name));
        foreach (var (name, action, partial) in new[]
                 { ("file-held-delete", "delete", true), ("file-held-archive", "archive", true), ("file-held-before-zip", "archive", false), ("shared-index-held", "delete", false) })
        {
            var failure = Replay(name, action);
            Plain(failure);
            Assert.Equal(RetireProblem.FileHeld, failure.Problem);
            Assert.Equal(partial, failure.Text.Contains("stays deleted"));
            Assert.Equal(name != "shared-index-held", failure.Text.Contains("6d4c6300-9f9c-4fe5-a76d-5091b6b1f11a.jsonl"));
        }
    }

    [Fact]
    public void Anything_else_is_said_in_plain_words_too()
    {
        // #971. A parser's text with every session file in order: it is about another file.
        var damaged = Replay("shared-index-damaged");
        Plain(damaged);
        Assert.Equal(RetireProblem.Other, damaged.Problem);
        Assert.StartsWith("A history or session file of Claude Code could not be read, and it is not known which.", damaged.Text);
        Assert.Contains("may not be archived completely", Replay("shared-index-damaged", "archive").Text);
        const string traceback = "Chat operation failed; originals/recovery receipts are kept. Traceback:\n  File \"x.py\", line 3\n";
        Assert.Equal(damaged, RetireFailure.Of(traceback + "json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)\n", "delete", home));
        Assert.StartsWith("The conversation changed while it was being archived", Replay("changed-since", "archive").Text);
        Assert.Contains("no history file of this conversation", Replay("no-conversation").Text);
        foreach (var said in new[] { traceback + "MemoryError: no room\n", "KeyError: 'sessionId'", "[Errno 28] No space left on device", "", null })
        {
            var unknown = RetireFailure.Of(said, "restore", home);
            Plain(unknown);
            Assert.StartsWith("The conversation could not be restored: ", unknown.Text);
            Assert.EndsWith("in Reframe's log.", unknown.Text);
        }
        Assert.Equal(RetireProblem.TimeLimit, RetireFailure.Of("Command 'x' timed out after 30 seconds", "delete", home).Problem);
        Assert.DoesNotContain("helper", RetireFailure.Of("the pty host connection closed", "delete", home, "unavailable").Text);
        // The same again, in another folder and for another id, is the same reason.
        Assert.Equal(RetireFailure.Of(@"No room at D:\ops\1a at 12", "delete", home).Key, RetireFailure.Of(@"No room at D:\ops\2b at 13", "delete", home).Key);
    }

    [Fact]
    public void No_recorded_answer_is_shown_as_it_came()
    {
        var all = JsonNode.Parse(File.ReadAllText(Path.Combine(TokenTestsRoot.Root, "fixtures", "history-failures", "claude.json")))!.AsObject();
        foreach (var (_, recorded) in all)
        {
            var answer = recorded!["answer"]!;
            var said = (string)(answer["result"]?["results"]?[0] ?? answer)["error"]!;
            // No session file is out of order: nothing can be named.
            var failure = RetireFailure.Of(said, "delete", home);
            Plain(failure);
            Assert.DoesNotContain(said, failure.Text);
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
        var session = Replay("session-file-empty");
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
