using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class AgentWorktreesTests
{
    [Fact]
    public void WorktreeStatusParsesActiveAndRecoveryAndEffectiveCwd()
    {
        var active = AgentWorktreeStatus.FromJson(JsonNode.Parse("""
        {
            "state": "active",
            "name": "feat-402",
            "path": "D:\\repo\\.openclaude\\worktrees\\feat-402",
            "branch": "worktree-feat-402",
            "originalCwd": "D:\\repo",
            "originalBranch": "main",
            "cwd": "D:\\repo\\.openclaude\\worktrees\\feat-402\\sub",
            "backend": "git",
            "canRemove": true,
            "retained": []
        }
        """))!;

        Assert.True(active.IsActive);
        Assert.False(active.IsRecovery);
        Assert.Equal("worktree: feat-402 (worktree-feat-402)", active.FormatBadge());
        Assert.Equal(@"D:\repo\.openclaude\worktrees\feat-402\sub", active.EffectiveCwd(@"D:\repo"));
        Assert.Contains("Return path: D:\\repo", active.FormatTooltip(@"D:\repo"));
        Assert.Contains("Effective cwd: D:\\repo\\.openclaude\\worktrees\\feat-402\\sub", active.FormatTooltip(@"D:\repo"));

        var recovery = AgentWorktreeStatus.FromJson(JsonNode.Parse("""
        {
            "state": "recovery",
            "originalCwd": "D:\\repo",
            "cwd": "D:\\repo",
            "recovery": "Checkout missing on disk",
            "canRemove": false,
            "retained": []
        }
        """))!;

        Assert.True(recovery.IsRecovery);
        Assert.False(recovery.IsActive);
        Assert.Equal("worktree: recovery", recovery.FormatBadge());
        Assert.Contains("Checkout missing on disk", recovery.FormatTooltip(@"D:\repo"));
    }

    [Theory]
    [InlineData("attached", "different-local-branch", "different-local-branch")]
    [InlineData("detached", null, "detached HEAD")]
    [InlineData("unknown", null, "branch unknown")]
    public void LiveHeadIsShownWithoutTreatingItAsTheOwnedBranch(string state, string? branch, string expected)
    {
        var payload = new JsonObject
        {
            ["name"] = "kept", ["state"] = "active", ["branch"] = branch, ["branchState"] = state,
        };
        var status = AgentWorktreeStatus.FromJson(payload)!;
        Assert.Equal($"worktree: kept ({expected})", status.FormatBadge());
        Assert.Contains($"Current checkout: {expected}", status.FormatTooltip("repo"));

        payload["active"] = true;
        payload["state"] = "changed";
        payload["canRemove"] = true;
        payload["files"] = 0;
        payload["commits"] = 1;
        var preview = AgentWorktreeExitPreview.FromJson(payload)!;
        Assert.Contains($"Current checkout: {expected}", preview.FormatSummary());
        Assert.Contains("1 commit in this checkout", preview.FormatSummary());
        Assert.Contains("Only the original owned Git branch is eligible", preview.RemoveWarning());
        Assert.DoesNotContain(expected, preview.RemoveWarning());
    }

    [Fact]
    public void ExitPreviewFormatsChangedCleanUnknownAndRemoveCommand()
    {
        var changed = AgentWorktreeExitPreview.FromJson(JsonNode.Parse("""
        {
            "active": true,
            "state": "changed",
            "canRemove": true,
            "discardRequired": true,
            "name": "feat-402",
            "path": "D:\\wt",
            "branch": "worktree-feat-402",
            "returnTo": "D:\\repo",
            "files": 2,
            "ignored": 1,
            "commits": 3,
            "backgroundCommands": 0
        }
        """))!;

        Assert.Equal("/worktree remove --discard", changed.RemoveCommand());
        Assert.Contains("2 uncommitted files", changed.FormatSummary());
        Assert.Contains("3 commits", changed.FormatSummary());
        Assert.Contains("permanently lost", changed.RemoveWarning());

        var clean = AgentWorktreeExitPreview.FromJson(JsonNode.Parse("""
        {
            "active": true,
            "state": "clean",
            "canRemove": true,
            "discardRequired": false,
            "files": 0,
            "commits": 0
        }
        """))!;

        Assert.Equal("/worktree remove", clean.RemoveCommand());
        Assert.Contains("Ignored files are not always visible", clean.FormatSummary());
        Assert.Contains("when eligible", clean.RemoveWarning());

        var commitsOnly = AgentWorktreeExitPreview.FromJson(JsonNode.Parse("""
        {
            "active": true,
            "state": "changed",
            "canRemove": true,
            "discardRequired": true,
            "branch": "worktree-feat-402",
            "files": 0,
            "commits": 2
        }
        """))!;

        Assert.Contains("2 commits on worktree-feat-402", commitsOnly.FormatSummary());
        Assert.Contains("Only the original owned Git branch is eligible", commitsOnly.RemoveWarning());
        Assert.DoesNotContain("The branch will be deleted", commitsOnly.FormatSummary());

        var unknownBlocked = AgentWorktreeExitPreview.FromJson(JsonNode.Parse("""
        {
            "active": true,
            "state": "unknown",
            "canRemove": false,
            "discardRequired": true,
            "reason": "Another conversation made this worktree"
        }
        """))!;

        Assert.False(unknownBlocked.CanRemove);
        Assert.Contains("state is unknown", unknownBlocked.FormatSummary());
        Assert.Contains("Another conversation made this worktree", unknownBlocked.RemoveWarning());
    }

    [Fact]
    public void ExitTurnRecheckPreventsDisposalOnNullRecoveryStaleOrFailure()
    {
        var active = AgentWorktreeStatus.FromJson(JsonNode.Parse("""{"state":"active","retained":[]}"""));
        var recovery = AgentWorktreeStatus.FromJson(JsonNode.Parse("""{"state":"recovery","recovery":"missing","retained":[]}"""));
        var cleared = AgentWorktreeStatus.FromJson(JsonNode.Parse("""{"state":"none","retained":[]}"""));

        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: false, turnError: null, 1, 2, cleared));
        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: "Denied", 1, 2, cleared));
        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: null, 1, 2, active));
        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: null, 1, 2, recovery));
        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: null, 1, 2, null));
        Assert.False(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: null, 2, 2, cleared));
        Assert.True(AgentWorktreeCommands.CanFinishAfterExitTurn(turnSubmitted: true, turnError: null, 1, 2, cleared));
    }

    [Fact]
    public void CommandsAndInertCrossProjectHandoffParseCorrectly()
    {
        Assert.True(AgentWorktreeCommands.IsWorktreeCommand("/worktree enter feat"));
        Assert.True(AgentWorktreeCommands.IsCdCommand("/cd src"));
        Assert.True(AgentWorktreeCommands.IsIdeOpenCommand("/ide open"));
        Assert.True(AgentWorktreeCommands.IsExitCommand("/exit"));
        Assert.True(AgentWorktreeCommands.IsExitCommand("/quit"));
        Assert.True(AgentWorktreeCommands.IsHistoryCommand("/sessions --all"));
        Assert.Equal("report 1234 --format json", AgentWorktreeCommands.BuildHistoryCommandArgs("/report", "1234 --format json"));

        var handoff = AgentHandoffPlan.FromJson(JsonNode.Parse("""
        {
            "kind": "switchDirectory",
            "sessionId": "00000000-0000-0000-0000-000000000001",
            "destination": "D:\\other-project",
            "command": "cd /d \"D:\\other-project\" && reframe-agent --resume 00000000-0000-0000-0000-000000000001",
            "isSameRepoSibling": false
        }
        """))!;

        Assert.False(handoff.IsInPlace);
        var rendered = handoff.FormatInertHandoff();
        Assert.Contains("inert", rendered, StringComparison.OrdinalIgnoreCase);
        Assert.Contains(@"D:\other-project", rendered);
        Assert.Contains("--resume 00000000-0000-0000-0000-000000000001", rendered);
        Assert.Null(handoff.CopyablePowerShellCommand);
    }

    [Fact]
    public void ManualHandoffCopiesOnlyTheKnownPowerShellLine()
    {
        const string transcript = @"D:\Profile A & B's (demo)\original.jsonl";
        const string expected = "& reframe-agent.exe --provider (Read-Host 'Provider') --model (Read-Host 'Model ID') --resume (Read-Host 'Absolute original transcript path')";
        var handoff = new AgentHandoffPlan("switchDirectory", "id", null, @"D:\Workspace", $"\nManual instructions (not a script):\nOriginal transcript: {transcript}\n{expected}", false);

        Assert.Contains(transcript, handoff.FormatInertHandoff());
        Assert.Equal(expected, handoff.CopyablePowerShellCommand);
        var altered = handoff with { Command = handoff.Command + " " + transcript };
        Assert.Null(altered.CopyablePowerShellCommand);
        Assert.Contains(transcript, altered.FormatInertHandoff());
    }

    [Fact]
    public void KeyboardCloseShortcutAndTrustedIdeDiscoveryWork()
    {
        var shortcut = Shortcuts.For(new KeyPress("KeyW", "W", Ctrl: true, Meta: false, Shift: true, Alt: false));
        Assert.Equal(new Shortcut.Named("closeSession"), shortcut);

        var roots = new[] { @"C:\Users\Test\AppData\Local\Programs", @"C:\Program Files" };
        var vsCode = @"C:\Users\Test\AppData\Local\Programs\Microsoft VS Code\Code.exe";
        var editors = AgentIdeDiscovery.Discover(
            roots,
            fileExists: p => string.Equals(p, vsCode, StringComparison.OrdinalIgnoreCase),
            isReparsePoint: _ => false);
        var editor = Assert.Single(editors);
        Assert.Equal("Visual Studio Code", editor.Name);
        Assert.Equal(vsCode, editor.Executable);

        Assert.True(AgentIdeDiscovery.IsTrustedExecutable(vsCode, roots, _ => true, _ => false));
        // Reject arbitrary project-local executable, unrecognized binary, non-exe, and redirected directory.
        Assert.False(AgentIdeDiscovery.IsTrustedExecutable(@"D:\Projects\repo\Code.exe", roots, _ => true, _ => false));
        Assert.False(AgentIdeDiscovery.IsTrustedExecutable(@"C:\Program Files\Other\evil.exe", roots, _ => true, _ => false));
        Assert.False(AgentIdeDiscovery.IsTrustedExecutable(@"C:\Program Files\Microsoft VS Code\bin\code.cmd", roots, _ => true, _ => false));
        Assert.False(AgentIdeDiscovery.IsTrustedExecutable(vsCode, roots, _ => true, p => p.EndsWith("Microsoft VS Code", StringComparison.OrdinalIgnoreCase)));
        Assert.Empty(AgentIdeDiscovery.Discover(roots, _ => false, _ => false));
    }

    [Fact]
    public void EditorRootRevalidationAndNullableExitCountsAndPaginatedMessages()
    {
        Assert.Null(AgentIdeDiscovery.ValidateEditorRootRevalidation(@"D:\wt", @"D:\wt", null));
        Assert.NotNull(AgentIdeDiscovery.ValidateEditorRootRevalidation(@"D:\wt", @"D:\repo", null));
        Assert.NotNull(AgentIdeDiscovery.ValidateEditorRootRevalidation(@"D:\wt", null, "busy"));

        var nullCounts = AgentWorktreeExitPreview.FromJson(JsonNode.Parse("""
        {
            "active": true,
            "state": "clean",
            "canRemove": true,
            "discardRequired": false,
            "files": null,
            "commits": null
        }
        """))!;
        Assert.Contains("state is unknown", nullCounts.FormatSummary());

        var longText = new string('X', 180) + " TAIL";
        var page = AgentMessagesPage.FromJson(JsonNode.Parse($$"""
        {
            "messages": [
                {"uuid": "11111111-1111-1111-1111-111111111111", "id": "m1", "role": "user", "content": "{{longText}}"},
                {"uuid": "22222222-2222-2222-2222-222222222222", "id": "m2", "role": "assistant", "content": "Hi there"}
            ],
            "total": 75,
            "offset": 0,
            "limit": 50,
            "truncated": true
        }
        """));
        Assert.Equal(2, page.Messages.Count);
        Assert.Equal(75, page.Total);
        Assert.Equal(50, page.Limit);
        Assert.True(page.Truncated);
        Assert.Equal("11111111-1111-1111-1111-111111111111", page.Messages[0].Id);
        Assert.Equal(longText, page.Messages[0].FullContent);
        Assert.Contains("TAIL", page.Messages[0].FormatFullReplayLine());
        Assert.DoesNotContain("TAIL", page.Messages[0].DisplayLine());
    }
}
