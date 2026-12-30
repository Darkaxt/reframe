using System.Text.Json.Nodes;
using Xunit;

namespace Reframe.Shell.Tests;

public class AgentResourceComposerTests
{
    [Fact]
    public void ExtractAtToken_matches_start_after_whitespace_and_queries_to_caret()
    {
        Assert.True(AgentResourceCompletion.TryExtractAtToken("@", 1, out var s1, out var l1, out var q1, out var tooLong1));
        Assert.Equal((0, 1, "", false), (s1, l1, q1, tooLong1));

        // Query goes up to caret, while tokenLength covers the full @token for replacement.
        Assert.True(AgentResourceCompletion.TryExtractAtToken("check @docs:readme now", 12, out var s2, out var l2, out var q2, out var tooLong2));
        Assert.Equal((6, 12, "docs:", false), (s2, l2, q2, tooLong2));
    }

    [Fact]
    public void ExtractAtToken_guards_caret_before_at_embedded_at_and_overlong_queries()
    {
        // Caret right before '@' is not inside the token.
        Assert.False(AgentResourceCompletion.TryExtractAtToken("check @docs:readme", 6, out _, out _, out _, out var tooLongBefore));
        Assert.False(tooLongBefore);

        Assert.False(AgentResourceCompletion.TryExtractAtToken("user@example.com", 16, out _, out _, out _, out var tooLongEmail));
        Assert.False(tooLongEmail);

        var overlong = "@" + new string('a', AgentResourceCompletion.MaxQueryUtf8Bytes + 1);
        Assert.False(AgentResourceCompletion.TryExtractAtToken(overlong, overlong.Length, out _, out _, out _, out var tooLong));
        Assert.True(tooLong);
    }

    [Fact]
    public void ApplyInsertion_replaces_exact_token_without_losing_surrounding_text()
    {
        var (text, caret) = AgentResourceCompletion.ApplyInsertion("read @doc:re and summarize", 5, 7, "@docs:file:///readme.md");
        Assert.Equal("read @docs:file:///readme.md and summarize", text);
        Assert.Equal(28, caret);
    }

    [Fact]
    public void MatchesFreshSelection_requires_same_instance_and_exact_item()
    {
        var item = new AgentResourceSuggestion("resource", "docs", "file:///readme.md", "@docs:file:///readme.md", "docs:file:///readme.md", "Readme", 1.0);
        var freshSame = new AgentResourceSuggestionsResult("ready", [item], null, 1, 1, 0, [], Instance: 7, ListGeneration: 2);
        var freshOtherInstance = freshSame with { Instance = 8 };
        var freshNone = freshSame with { State = "none" };
        var freshRemoved = freshSame with { Items = [] };

        Assert.True(AgentResourceCompletion.MatchesFreshSelection(freshSame, 7, item));
        Assert.False(AgentResourceCompletion.MatchesFreshSelection(freshOtherInstance, 7, item));
        Assert.False(AgentResourceCompletion.MatchesFreshSelection(freshNone, 7, item));
        Assert.False(AgentResourceCompletion.MatchesFreshSelection(freshSame with { State = "changed" }, 7, item));
        Assert.False(AgentResourceCompletion.MatchesFreshSelection(freshRemoved, 7, item));
    }

    [Fact]
    public void ParseResourceSuggestions_reads_integer_notOffered_and_items()
    {
        var payload = new JsonObject
        {
            ["kind"] = "mcp_prepared",
            ["state"] = "ready",
            ["resources"] = 2,
            ["servers"] = 1,
            ["failedServers"] = new JsonArray("broken"),
            ["notOffered"] = 3,
            ["items"] = new JsonArray
            {
                new JsonObject
                {
                    ["kind"] = "resource",
                    ["server"] = "docs",
                    ["uri"] = "file:///readme.md",
                    ["insert"] = "@docs:file:///readme.md",
                    ["label"] = "docs:file:///readme.md",
                    ["description"] = "Project readme",
                    ["score"] = 1.0,
                },
            },
        };

        var parsed = ShellController.ParseResourceSuggestions(payload, instance: 4, listGeneration: 9);
        Assert.Equal("ready", parsed.State);
        Assert.Equal(2, parsed.Resources);
        Assert.Equal(1, parsed.Servers);
        Assert.Equal(3, parsed.NotOffered);
        Assert.Equal(4, parsed.Instance);
        Assert.Equal(9, parsed.ListGeneration);
        Assert.Equal(["broken"], parsed.FailedServers);
        var item = Assert.Single(parsed.Items);
        Assert.Equal("@docs:file:///readme.md", item.Insert);
        Assert.Equal("Project readme", item.Description);
    }

    [Fact]
    public void FormatNotices_show_prepared_attachment_and_shortened_result_states()
    {
        var prepared = ShellController.FormatPreparedNotice(new JsonObject
        {
            ["state"] = "changed",
            ["resources"] = 3,
            ["servers"] = 2,
            ["notOffered"] = 1,
            ["failedServers"] = new JsonArray("broken"),
        });
        Assert.Contains("MCP resources updated", prepared);
        Assert.Contains("3 resources across 2 servers", prepared);
        Assert.Contains("1 not offered", prepared);
        Assert.Contains("failed: broken", prepared);

        var attached = ShellController.FormatResourceAttachmentNotice(new JsonObject
        {
            ["state"] = "failed",
            ["server"] = "docs",
            ["uri"] = "file:///a.txt",
            ["text"] = "permission denied",
        });
        Assert.Equal("Resource failed docs:file:///a.txt — permission denied", attached);

        var longText = new string('x', 5000);
        var shortened = ShellController.FormatResourceResultNotice(new JsonObject
        {
            ["tool"] = "ReadMcpResourceTool",
            ["is_error"] = false,
            ["text"] = longText,
        });
        Assert.EndsWith("… [display shortened]", shortened);
    }

    [Fact]
    public void FormatResourceResultNotice_preserves_header_coverage_saved_token_and_blob_tokens_on_long_body()
    {
        var notice = ShellController.FormatResourceResultNotice(new JsonObject
        {
            ["tool"] = "ReadMcpResourceTool",
            ["header"] = "ReadMcpResourceTool docs fixture:mixed",
            ["is_error"] = false,
            ["coverage"] = "Incomplete, failed servers: bad (timeout). Answered, with number of entries: docs (2)",
            ["saved"] = new JsonObject
            {
                ["path"] = @"E:\Temp\saved.txt",
                ["readFilePath"] = "mcp-result:11111111-1111-1111-1111-111111111111",
                ["bytes"] = 70000,
            },
            ["blobs"] = new JsonArray
            {
                new JsonObject
                {
                    ["mimeType"] = "application/octet-stream",
                    ["path"] = @"E:\Temp\blob.bin",
                    ["readFilePath"] = "mcp-result:22222222-2222-2222-2222-222222222222",
                    ["bytes"] = 3,
                },
            },
            ["body"] = new string('a', 6000),
        });

        Assert.StartsWith("ReadMcpResourceTool docs fixture:mixed\n", notice);
        Assert.Contains("Incomplete, failed servers: bad (timeout)", notice);
        Assert.Contains("mcp-result:11111111-1111-1111-1111-111111111111", notice);
        Assert.Contains("mcp-result:22222222-2222-2222-2222-222222222222", notice);
        Assert.EndsWith("… [display shortened]", notice);
    }

    [Fact]
    public void FormatResourceResultNotice_shows_requested_target_and_no_content_for_empty_read()
    {
        var notice = ShellController.FormatResourceResultNotice(new JsonObject
        {
            ["tool"] = "ReadMcpResourceTool",
            ["header"] = "ReadMcpResourceTool docs fixture:empty",
            ["is_error"] = false,
            ["empty"] = true,
            ["body"] = """{"contents":[]}""",
        });

        Assert.StartsWith("ReadMcpResourceTool docs fixture:empty\n[No content returned]", notice);
    }

    [Fact]
    public void FormatResourceResultEntries_preserves_earlier_incomplete_coverage_and_saved_token_across_results()
    {
        var metas = new List<string>
        {
            "ListMcpResourcesTool (all servers)\n[Incomplete, failed servers: bad (timeout)]\n[Complete result saved to E:\\Temp\\list.json (Read file_path=mcp-result:aaaa)]",
            "ReadMcpResourceTool docs fixture:two",
        };

        var combined = ShellController.FormatResourceResultEntries(metas, new string('r', 5000));
        Assert.True(combined.Length <= 4096);
        Assert.Contains("Incomplete, failed servers: bad (timeout)", combined);
        Assert.Contains("Read file_path=mcp-result:aaaa", combined);
        Assert.Contains("ReadMcpResourceTool docs fixture:two", combined);
        Assert.EndsWith("… [display shortened]", combined);
    }

    [Fact]
    public void FormatResourceResultNotice_includes_images_blobs_overflow_and_shortened_flags()
    {
        var notice = ShellController.FormatResourceResultNotice(new JsonObject
        {
            ["tool"] = "mcp__docs__fetch",
            ["header"] = "mcp__docs__fetch",
            ["is_error"] = false,
            ["images"] = 2,
            ["blobsOmitted"] = 32,
            ["blobsReadFilePath"] = "mcp-result:33333333-3333-3333-3333-333333333333",
            ["shortened"] = true,
            ["body"] = "short body",
        });

        Assert.Contains("[2 image(s) attached for the model]", notice);
        Assert.Contains("32 more saved blob(s); full list in Read file_path=mcp-result:33333333-3333-3333-3333-333333333333", notice);
        Assert.Contains("[Display shortened]", notice);
    }

    [Fact]
    public void FormatResourceResultEntries_bounds_many_metas_and_reports_omitted_count_without_silent_drop()
    {
        var metas = new List<string>
        {
            "ListMcpResourcesTool (all servers)\n[Incomplete, failed servers: bad (timeout)]\n[Complete result saved to E:\\Temp\\list.json (Read file_path=mcp-result:critical)]",
        };
        for (var i = 0; i < 40; i++)
            metas.Add($"ReadMcpResourceTool docs fixture:item-{i:D2} " + new string('m', 120));

        var combined = ShellController.FormatResourceResultEntries(metas, new string('b', 5000));
        Assert.True(combined.Length <= 4096);
        Assert.Contains("earlier resource result(s) omitted; see session history", combined);
        Assert.Contains("Incomplete, failed servers: bad (timeout)", combined);
        Assert.Contains("Read file_path=mcp-result:critical", combined);
        Assert.Contains("fixture:item-39", combined);
    }

    [Fact]
    public void ApplyResourceSuggestionsReply_cancelled_none_releases_matching_wait_without_reviving_ui()
    {
        var released = 0;
        var reply = new JsonObject
        {
            ["state"] = "none",
            ["text"] = "No MCP resources prepared.",
        };

        var result = ShellController.ApplyResourceSuggestionsReply(
            reply,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 3,
            cancelled: true,
            releaseMatchingNone: () => released++);

        Assert.Null(result);
        Assert.Equal(1, released);
    }

    [Fact]
    public void ApplyResourceSuggestionsReply_uncancelled_none_releases_and_returns_parsed_reply()
    {
        var released = 0;
        var reply = new JsonObject
        {
            ["state"] = "none",
            ["text"] = "No MCP resources prepared.",
        };

        var result = ShellController.ApplyResourceSuggestionsReply(
            reply,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 3,
            cancelled: false,
            releaseMatchingNone: () => released++);

        Assert.NotNull(result);
        Assert.Equal("none", result!.State);
        Assert.Equal(5, result.Instance);
        Assert.Equal(3, result.ListGeneration);
        Assert.Equal(1, released);
    }

    [Fact]
    public void ApplyResourceSuggestionsReply_stale_generation_or_changed_context_never_releases_newer_lease()
    {
        var released = 0;
        var noneReply = new JsonObject { ["state"] = "none" };

        // Newer lease bumped generation while the old request was in flight.
        Assert.Null(ShellController.ApplyResourceSuggestionsReply(
            noneReply,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 4,
            cancelled: true,
            releaseMatchingNone: () => released++));
        Assert.Null(ShellController.ApplyResourceSuggestionsReply(
            noneReply,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 4,
            cancelled: false,
            releaseMatchingNone: () => released++));

        // Different connection, closed connection, or replaced host instance.
        Assert.Null(ShellController.ApplyResourceSuggestionsReply(
            noneReply,
            instance: 5,
            requestGeneration: 3,
            sameContext: false,
            currentGeneration: 3,
            cancelled: true,
            releaseMatchingNone: () => released++));

        Assert.Equal(0, released);
    }

    [Fact]
    public void ApplyResourceSuggestionsReply_cancelled_ready_does_not_release_or_revive_ui()
    {
        var released = 0;
        var readyReply = new JsonObject
        {
            ["state"] = "ready",
            ["resources"] = 1,
            ["servers"] = 1,
        };

        var result = ShellController.ApplyResourceSuggestionsReply(
            readyReply,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 3,
            cancelled: true,
            releaseMatchingNone: () => released++);

        Assert.Null(result);
        Assert.Equal(0, released);
    }

    [Fact]
    public void ApplyResourceSuggestionsReply_missing_state_defaulting_to_none_does_not_release()
    {
        var released = 0;
        var missingState = new JsonObject { ["text"] = "malformed reply" };

        var cancelledResult = ShellController.ApplyResourceSuggestionsReply(
            missingState,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 3,
            cancelled: true,
            releaseMatchingNone: () => released++);
        var uncancelledResult = ShellController.ApplyResourceSuggestionsReply(
            missingState,
            instance: 5,
            requestGeneration: 3,
            sameContext: true,
            currentGeneration: 3,
            cancelled: false,
            releaseMatchingNone: () => released++);

        Assert.Null(cancelledResult);
        Assert.NotNull(uncancelledResult);
        Assert.Equal("none", uncancelledResult!.State);
        Assert.Equal(0, released);
    }

    const string Thread = "thread";
    const int Instance = 5;
    const string PreparedDetails = "Prepared for your next message: 2 MCP resources of 1 servers. Type @ to choose one."
        + " Incomplete, failed servers: bad (timeout).";

    static ShellController OpenShell()
    {
        var shell = new ShellController();
        shell.HostSessions[Thread] = new Core.HostSession(Thread, Instance, 0, null, null, null);
        return shell;
    }

    // As the host sends it: the event carries counts only, its details come as the answer of the turn.
    static void ReportPrepared(ShellController shell) => shell.HandleAgentResourceEvent(Thread, Instance,
        new JsonObject { ["kind"] = "mcp_prepared", ["state"] = "ready", ["resources"] = 2, ["servers"] = 1 });

    static void Done(ShellController shell, string? local, bool prepared) => shell.HandleAgentDonePreview(Thread, Instance,
        new JsonObject { ["kind"] = "done", ["error"] = null, ["local"] = local, ["prepared"] = prepared });

    static void Prepare(ShellController shell, string details = PreparedDetails)
    {
        ReportPrepared(shell);
        Done(shell, details, prepared: true);
    }

    static long Generation(ShellController shell) => long.Parse(shell.AgentResourceSnapshot(Thread).Split('|')[1]);

    static void DismissedNone(ShellController shell, long requestGeneration) =>
        Assert.Null(ShellController.ApplyResourceSuggestionsReply(
            new JsonObject { ["kind"] = "mcp_prepared", ["state"] = "none", ["text"] = "Settings or instructions changed." },
            Instance, requestGeneration, sameContext: true, Generation(shell), cancelled: true,
            () => shell.ReleaseMatchingPreparation(Thread, Instance)));

    [Fact]
    public void AgentPreview_dismissed_none_clears_all_of_the_preparation_and_keeps_other_results()
    {
        var shell = OpenShell();
        Prepare(shell);
        shell.HandleAgentResourceEvent(Thread, Instance,
            new JsonObject { ["kind"] = "resource_result", ["header"] = "Read docs a.txt", ["body"] = "contents" });
        var shown = shell.AgentPreview(Thread);
        Assert.Contains("MCP resources prepared", shown);
        Assert.Contains(PreparedDetails, shown);

        DismissedNone(shell, Generation(shell));

        Assert.Equal("Read docs a.txt: contents", shell.AgentPreview(Thread).Trim());
    }

    [Fact]
    public void AgentPreview_other_local_output_while_prepared_is_shown_and_outlives_the_preparation()
    {
        var shell = OpenShell();
        Prepare(shell);
        shell.BeginAgentResourceTurn(Thread, "/mcp help");
        Done(shell, "Usage: /mcp status", prepared: true);
        var shown = shell.AgentPreview(Thread);
        Assert.Contains("Usage: /mcp status", shown);
        Assert.Contains(PreparedDetails, shown);

        DismissedNone(shell, Generation(shell));

        Assert.Equal("Usage: /mcp status", shell.AgentPreview(Thread).Trim());
    }

    const string ServerRows = "MCP startup: ready\ndocs: connected; resources loaded (2)";

    static void Status(ShellController shell, string command = "/mcp status")
    {
        shell.BeginAgentResourceTurn(Thread, command);
        Done(shell, PreparedDetails + "\n" + ServerRows, prepared: true);
    }

    [Theory]
    [InlineData("/mcp")]
    [InlineData(" /mcp  status\n")]
    public void AgentPreview_status_belongs_to_the_held_preparation_and_goes_with_it(string command)
    {
        var shell = OpenShell();
        Prepare(shell);
        Status(shell, command);
        var shown = shell.AgentPreview(Thread);
        Assert.Contains(ServerRows, shown);
        Assert.Equal(2, shown.Split("Prepared for your next message").Length); // Promised once.

        // Other output after it replaces neither, and stays when both go.
        shell.BeginAgentResourceTurn(Thread, "/mcp help");
        Done(shell, "Usage: /mcp status", prepared: true);
        Assert.Contains(ServerRows, shell.AgentPreview(Thread));

        DismissedNone(shell, Generation(shell));

        Assert.Equal("Usage: /mcp status", shell.AgentPreview(Thread).Trim());
    }

    [Fact]
    public void AgentPreview_newer_preparation_replaces_an_older_status_and_survives_its_none()
    {
        var shell = OpenShell();
        Prepare(shell);
        Status(shell);
        var older = Generation(shell);
        shell.BeginAgentResourceTurn(Thread, "/mcp prepare");
        Prepare(shell, "newer details");

        DismissedNone(shell, older);

        var shown = shell.AgentPreview(Thread);
        Assert.Contains("newer details", shown);
        Assert.DoesNotContain(ServerRows, shown);
    }

    [Fact]
    public void AgentPreview_status_without_a_preparation_is_ordinary_output()
    {
        var shell = OpenShell();
        shell.BeginAgentResourceTurn(Thread, "/mcp status");
        Done(shell, "No MCP servers", prepared: false);

        Assert.Equal("No MCP servers", shell.AgentPreview(Thread).Trim());
    }

    [Theory]
    [InlineData("/mcp help")]
    [InlineData("/mcp status docs")]
    [InlineData("/mcp STATUS")]
    [InlineData("/mcpx")]
    [InlineData("say /mcp status")]
    public void IsResourceStatusCommand_rejects_what_the_host_does_not_read_as_status(string text) =>
        Assert.False(ShellController.IsResourceStatusCommand(text));

    [Fact]
    public void AgentPreview_stale_none_keeps_a_newer_preparation()
    {
        var shell = OpenShell();
        Prepare(shell, "older details");
        var older = Generation(shell);
        Prepare(shell, "newer details");

        DismissedNone(shell, older);

        var shown = shell.AgentPreview(Thread);
        Assert.Contains("MCP resources prepared", shown);
        Assert.Contains("newer details", shown);
        Assert.DoesNotContain("older details", shown);
    }

    [Theory]
    [InlineData(true)] // A matching none came before the end of the turn.
    [InlineData(false)] // The host released it itself.
    public void AgentPreview_preparation_released_before_its_turn_ended_is_not_called_prepared(bool byNone)
    {
        var shell = OpenShell();
        ReportPrepared(shell);
        if (byNone) DismissedNone(shell, Generation(shell));
        Done(shell, PreparedDetails, prepared: byNone);

        var shown = shell.AgentPreview(Thread);
        Assert.DoesNotContain("Prepared for your next message", shown);
        Assert.DoesNotContain("MCP resources prepared", shown);
        Assert.Contains("released", shown);
    }

    [Fact]
    public void AgentPreview_preparation_ends_with_its_turn_or_host_instance()
    {
        var shell = OpenShell();
        Prepare(shell);
        Done(shell, null, prepared: false);
        Assert.Equal("", shell.AgentPreview(Thread).Trim());

        Prepare(shell);
        shell.HostSessions.Remove(Thread);
        Assert.Equal("", shell.AgentPreview(Thread).Trim());
    }
}
