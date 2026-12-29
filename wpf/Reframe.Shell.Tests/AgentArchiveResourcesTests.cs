using System.Diagnostics;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Synthetic saved tool results (docs/agent-resources.md R7/R15). Receipts are opaque to the archive, so any bytes do.</summary>
public sealed class AgentArchiveResourcesTests : IDisposable
{
    private const string Id = "a51f6eef-059c-4732-8d15-c4b2d2448e65";
    private const string Resource = "abcdef01-2345-4678-9abc-def012345678";
    private const string Original = "{\"message\":\"one\"}\n";
    private readonly string root = Path.Combine(Path.GetTempPath(), "reframe-agent-resources-test-" + Guid.NewGuid().ToString("N"));
    private string Profile => Path.Combine(root, "profile");
    private string ArchiveRoot => Path.Combine(root, "archives");
    private string Transcript => Path.Combine(Profile, "agent-sessions", Id + ".jsonl");
    private string Results => Path.Combine(Profile, "agent-sessions", "tool-results", Id);
    private string CleanupRecord => Results + ".cleanup.json";

    public AgentArchiveResourcesTests()
    {
        Directory.CreateDirectory(Results);
        File.WriteAllText(Transcript, Original);
    }

    private string Save(string ext, byte[] bytes, string? id = null, string? folder = null)
    {
        var path = Path.Combine(folder ?? Results, $"{id ?? Guid.NewGuid().ToString()}.{ext}");
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllBytes(path, bytes);
        File.WriteAllBytes(Path.ChangeExtension(path, ".receipt"), RandomNumberGenerator.GetBytes(300));
        return path;
    }

    private static Dictionary<string, string> Digests(string folder) =>
        Directory.EnumerateFiles(folder, "*", SearchOption.AllDirectories).ToDictionary(
            p => Path.GetRelativePath(folder, p), p => Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(p))));

    private static ArchiveEntry Entry(string archive) =>
        new() { Id = Id, Archive = archive, Sha256 = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(archive))) };

    private string Zip(params (string Name, string Text)[] entries)
    {
        Directory.CreateDirectory(ArchiveRoot);
        var path = Path.Combine(ArchiveRoot, Guid.NewGuid() + ".zip");
        using var zip = ZipFile.Open(path, ZipArchiveMode.Create);
        foreach (var (name, text) in entries)
        {
            using var writer = new StreamWriter(zip.CreateEntry(name).Open());
            writer.Write(text);
        }
        return path;
    }

    [Fact]
    public void EveryOwnedByteReturnsAndNothingElseMoves()
    {
        Save("pdf", RandomNumberGenerator.GetBytes(256 * 1024));
        Save("bin", RandomNumberGenerator.GetBytes(12 * 1024 * 1024));
        Save("json", []);
        for (var i = 0; i < 1025; i++) Save("txt", BitConverter.GetBytes(i));
        var owned = Digests(Results);
        // An LSP result, half a pair and a name Rust never writes.
        string[] foreign = [Guid.NewGuid().ToString(), Guid.NewGuid() + ".txt", "notes.txt"];
        foreach (var name in foreign) File.WriteAllText(Path.Combine(Results, name), name);
        var other = Path.Combine(Path.GetDirectoryName(Results)!, Guid.NewGuid().ToString());
        Save("txt", [1], folder: other);
        var others = Digests(other);

        var prepared = AgentArchive.Prepare(Profile, Id);
        Assert.Equal(1L + owned.Count, prepared.Files);
        var (archive, sha) = AgentArchive.Retire(Profile, prepared, ArchiveRoot)!.Value;
        Assert.False(File.Exists(Transcript));
        Assert.Equal(foreign.Order(StringComparer.Ordinal), Digests(Results).Keys.Order(StringComparer.Ordinal));
        Assert.False(File.Exists(CleanupRecord));

        AgentArchive.Restore(Profile, new ArchiveEntry { Id = Id, Archive = archive, Sha256 = sha });
        Assert.Equal(Original, File.ReadAllText(Transcript));
        var restored = Digests(Results);
        foreach (var name in foreign) Assert.True(restored.Remove(name));
        Assert.Equal(owned.OrderBy(p => p.Key, StringComparer.Ordinal), restored.OrderBy(p => p.Key, StringComparer.Ordinal));
        Assert.Equal(others, Digests(other));
        Assert.Empty(Directory.EnumerateDirectories(Results));
        Assert.False(File.Exists(CleanupRecord));
    }

    [Fact]
    public void PermanentDeletionRemovesOnlyTheConfirmedPairs()
    {
        Save("txt", [1, 2, 3]);
        var lsp = Path.Combine(Results, Guid.NewGuid().ToString());
        File.WriteAllText(lsp, "lsp");
        Assert.Null(AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), null));
        Assert.False(File.Exists(Transcript));
        Assert.Equal(new[] { lsp }, Directory.GetFileSystemEntries(Results));
    }

    [Theory]
    [InlineData("changed")]
    [InlineData("added")]
    [InlineData("open")]
    [InlineData("archive")]
    [InlineData("pending")]
    public void ARefusedRetirementKeepsEverythingAndLeavesNoArchive(string problem)
    {
        var saved = Save("txt", [1, 2, 3]);
        Save("bin", [4]);
        var prepared = AgentArchive.Prepare(Profile, Id);
        FileStream? viewer = null;
        if (problem == "changed") File.WriteAllBytes(saved, [1, 2, 4]);
        if (problem == "added") Save("txt", [5]);
        if (problem == "open") viewer = new FileStream(saved, FileMode.Open, FileAccess.Read, FileShare.Read);
        if (problem == "archive") File.WriteAllText(ArchiveRoot, "a file where the folder should be");
        if (problem == "pending") File.WriteAllBytes(Path.ChangeExtension(saved, ".pending"), []);
        using (viewer)
        {
            var before = Digests(Path.Combine(Profile, "agent-sessions"));
            var error = Record.Exception(() => AgentArchive.Retire(Profile, prepared, ArchiveRoot));
            Assert.True(error is IOException or InvalidDataException, error?.ToString() ?? "Retired");
            Assert.Equal(before, Digests(Path.Combine(Profile, "agent-sessions")));
            if (problem is "open" or "pending" or "changed")
                Assert.ThrowsAny<Exception>(() => AgentArchive.Retire(Profile, prepared, null));
            Assert.Equal(before, Digests(Path.Combine(Profile, "agent-sessions")));
        }
        if (Directory.Exists(ArchiveRoot)) Assert.Empty(Directory.GetFiles(ArchiveRoot));
    }

    [Fact]
    public void AnUncommittedSaveIsNotOfferedForRetirementAndTellsHowToRecover()
    {
        var saved = Save("txt", [1]);
        var marker = Path.ChangeExtension(saved, ".pending");
        File.WriteAllBytes(marker, []);
        Assert.Contains("Resume the chat", Assert.Throws<IOException>(() => AgentArchive.Prepare(Profile, Id)).Message);
        Assert.True(File.Exists(saved) && File.Exists(marker));
        File.Delete(marker);
        // A crash before the marker was complete: Rust had created no other file, and never reclaims it.
        var alone = Path.Combine(Results, Guid.NewGuid() + ".pending");
        File.WriteAllBytes(alone, []);
        var prepared = AgentArchive.Prepare(Profile, Id);
        Assert.Equal(3L, prepared.Files);
        Assert.Null(AgentArchive.Retire(Profile, prepared, null));
        Assert.Equal(new[] { alone }, Directory.GetFileSystemEntries(Results));
    }

    [Fact]
    public void ATranscriptOnlyArchiveStillRestores()
    {
        File.Delete(Transcript);
        AgentArchive.Restore(Profile, Entry(Zip((Id + ".jsonl", Original))));
        Assert.Equal(Original, File.ReadAllText(Transcript));
        Assert.Empty(Directory.GetFileSystemEntries(Results));
    }

    [Theory]
    [InlineData("tool-results/" + Id + "/" + Resource + ".txt")]
    [InlineData("tool-results/" + Id + "/" + Resource + ".txt", "tool-results/" + Id + "/" + Resource + ".md", "tool-results/" + Id + "/" + Resource + ".receipt")]
    [InlineData("tool-results/" + Id + "/" + Resource + ".txt", "tool-results/" + Id + "/" + Resource + ".txt", "tool-results/" + Id + "/" + Resource + ".receipt")]
    [InlineData("tool-results/" + Id + "/" + Resource + ".exe", "tool-results/" + Id + "/" + Resource + ".receipt")]
    [InlineData("tool-results/" + Id + "/" + Resource + ".txt", "tool-results/" + Id + "/" + Resource + ".receipt", "tool-results/" + Id + "/" + Resource + ".pending")]
    [InlineData("tool-results/" + Resource + "/" + Resource + ".txt", "tool-results/" + Resource + "/" + Resource + ".receipt")]
    [InlineData("tool-results/" + Id + "/../" + Resource + ".txt", "tool-results/" + Id + "/../" + Resource + ".receipt")]
    [InlineData("extra.txt")]
    public void AnArchiveWithOtherMembersWritesNothing(params string[] names)
    {
        File.Delete(Transcript);
        var archive = Entry(Zip([(Id + ".jsonl", Original), .. names.Select(n => (n, "x"))]));
        Assert.Throws<InvalidDataException>(() => AgentArchive.Restore(Profile, archive));
        Assert.Empty(Digests(Path.Combine(Profile, "agent-sessions")));
    }

    [Theory]
    [InlineData("txt")]
    [InlineData("md")]
    [InlineData("receipt")]
    [InlineData("pending")]
    public void RestoreNeverOverwritesAnExistingResource(string ext)
    {
        Save("txt", [1], Resource);
        Save("bin", [2]);
        var (archive, _) = AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), ArchiveRoot)!.Value;
        Directory.CreateDirectory(Results);
        var existing = Path.Combine(Results, $"{Resource}.{ext}");
        File.WriteAllText(existing, "newer");
        Assert.Throws<IOException>(() => AgentArchive.Restore(Profile, Entry(archive)));
        Assert.False(File.Exists(Transcript));
        Assert.Equal(new[] { existing }, Directory.GetFileSystemEntries(Results));
        Assert.Equal("newer", File.ReadAllText(existing));
        File.Delete(existing);
        AgentArchive.Restore(Profile, Entry(archive));
        Assert.Equal(4, Directory.GetFiles(Results).Length);
    }

    // What a crash leaves: the record is complete, and the transcript tells which side of the switch it was on.
    private void Interrupt(PreparedHistory prepared, string kind, string? token = null, string archive = "", string sha256 = "") =>
        File.WriteAllText(CleanupRecord, new JsonObject
        {
            ["kind"] = kind,
            ["token"] = token ?? Guid.NewGuid().ToString("N"),
            ["transcript"] = new JsonObject { ["name"] = Id, ["bytes"] = Original.Length, ["sha256"] = prepared.Sha256 },
            ["members"] = prepared.Raw["members"]!.DeepClone(),
            ["chat"] = new JsonObject
            {
                ["id"] = Id, ["label"] = "Chat", ["cwd"] = @"D:\Project", ["agentThreadId"] = Resource,
                ["archive"] = archive, ["sha256"] = sha256, ["operation"] = "agent",
            },
        }.ToJsonString());

    private static AppState StateWithChat(out SessionRecord record)
    {
        record = new SessionRecord
        {
            Id = Resource, ClaudeSessionId = Id, Cwd = @"D:\Project", Name = "Chat", Lifecycle = "ended",
            Launch = new LaunchOptions { Provider = "chatgpt", UseRustAgent = true, Effort = "high" },
        };
        var state = new AppState();
        state.Sessions[record.Id] = record;
        state.Sessions["other"] = new SessionRecord { Id = "other", ClaudeSessionId = "other", Lifecycle = "ended" };
        return state;
    }

    [Fact]
    public void ACrashBeforeTheStateIsSavedLosesNeitherTheArchiveNorTheRestoredChat()
    {
        Save("txt", [1]);
        var state = StateWithChat(out var record);
        var stored = AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), ArchiveRoot, ChatHistory.ArchiveOf(record, "Chat", "", "", "agent"))!.Value;

        // The process ends here: the state still lists the live chat.
        var archived = Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Equal(AgentOutcomeKind.Archived, archived.Kind);
        Assert.True(ChatHistory.Recovered(state, archived, 1));
        Assert.False(ChatHistory.Recovered(state, archived, 1));
        Assert.Equal("other", Assert.Single(state.Sessions).Key);
        var entry = Assert.Single(state.Archives!);
        Assert.Equal((Id, Resource, "high", stored.Archive, stored.Sha256), (entry.Id, entry.AgentThreadId, entry.AgentEffort, entry.Archive, entry.Sha256));
        // Until the state is on disk the same outcome is found again, and nothing replaces it.
        Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Throws<IOException>(() => AgentArchive.Restore(Profile, entry, awaitConfirm: true));
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.Empty(AgentArchive.Recover(Profile).Outcomes);

        AgentArchive.Restore(Profile, entry, awaitConfirm: true);
        // And here: the state still lists the archive.
        var restored = Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Equal(AgentOutcomeKind.Restored, restored.Kind);
        Assert.True(ChatHistory.Recovered(state, restored, 2));
        Assert.False(ChatHistory.Recovered(state, restored, 2));
        Assert.Empty(state.Archives!);
        Assert.Equal((Id, true), (state.Sessions[Resource].ClaudeSessionId, state.Sessions[Resource].Launch.UseRustAgent));
        Assert.Throws<IOException>(() => AgentArchive.Prepare(Profile, Id));
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.False(File.Exists(CleanupRecord));
        Assert.Equal(3L, AgentArchive.Prepare(Profile, Id).Files);
        Assert.True(File.Exists(stored.Archive));
    }

    [Fact]
    public void ACrashAfterADeletionStillRemovesTheChatFromTheState()
    {
        var state = StateWithChat(out var record);
        Assert.Null(AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), null, ChatHistory.ArchiveOf(record, "Chat", "", "", "agent")));
        var deleted = Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Equal(AgentOutcomeKind.Deleted, deleted.Kind);
        Assert.True(ChatHistory.Recovered(state, deleted, 1));
        Assert.False(state.Sessions.ContainsKey(Resource));
        Assert.Null(state.Archives);
    }

    [Theory]
    [InlineData("untouched")]
    [InlineData("continued")]
    [InlineData("foreign archive")]
    [InlineData("other history")]
    [InlineData("missing result")]
    [InlineData("replaced result")]
    public void AnArchiveIsDroppedOnlyWhenItIsOursAndTheChatIsStillWhole(string found)
    {
        var saved = Save("txt", [1]);
        var prepared = AgentArchive.Prepare(Profile, Id);
        var token = Guid.NewGuid().ToString("N");
        Directory.CreateDirectory(ArchiveRoot);
        var archive = Path.Combine(ArchiveRoot, $"agent-{Id}-{token}.zip");
        File.WriteAllText(archive, "verified copy");
        Interrupt(prepared, "archive", token, archive, Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(archive))));
        if (found == "continued") File.AppendAllText(Transcript, "{\"message\":\"two\"}\n");
        if (found == "foreign archive") File.WriteAllText(archive, "someone else's");
        if (found == "other history") File.WriteAllText(Transcript, "{\"message\":\"new\"}\n");
        if (found == "missing result") File.Delete(saved);
        if (found == "replaced result") File.WriteAllBytes(saved, [2]);
        var live = File.ReadAllText(Transcript);

        var recovery = AgentArchive.Recover(Profile);
        Assert.Equal(0, recovery.Remaining);
        Assert.Equal(live, File.ReadAllText(Transcript));
        Assert.Equal(found != "missing result", File.Exists(saved));
        Assert.Equal(found is not ("untouched" or "continued"), File.Exists(archive));
        if (found == "replaced result") Assert.Equal(new byte[] { 2 }, File.ReadAllBytes(saved));
        if (found is "other history" or "missing result" or "replaced result")
        {
            var state = StateWithChat(out _);
            var outcome = Assert.Single(recovery.Outcomes);
            Assert.Equal(AgentOutcomeKind.ArchivedBesideNewHistory, outcome.Kind);
            Assert.True(ChatHistory.Recovered(state, outcome, 1));
            Assert.True(state.Sessions.ContainsKey(Resource));
            Assert.Equal(archive, Assert.Single(state.Archives!).Archive);
        }
        else
        {
            Assert.Empty(recovery.Outcomes);
            Assert.False(File.Exists(CleanupRecord));
        }
    }

    [Fact]
    public void UnrelatedTranscriptDoesNotCompleteAnInterruptedRestore()
    {
        var saved = Save("txt", [1]);
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore");
        File.WriteAllText(Transcript, "other history");
        var outcome = Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Equal(AgentOutcomeKind.ArchivedBesideNewHistory, outcome.Kind);
        Assert.Equal("other history", File.ReadAllText(Transcript));
        Assert.Equal(new byte[] { 1 }, File.ReadAllBytes(saved));
    }

    [Fact]
    public void ForeignFilesWithTheNamesOfOursAreLeftAlone()
    {
        Save("txt", [1], Resource);
        var token = Guid.NewGuid().ToString("N");
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore", token);
        File.Delete(Transcript);
        var stage = Path.Combine(Path.GetDirectoryName(Results)!, ".restore-" + token);
        Directory.CreateDirectory(stage);
        string[] foreign = [Path.Combine(stage, Resource + ".txt"), Path.Combine(stage, Id + ".jsonl"), CleanupRecord + ".tmp"];
        foreach (var path in foreign) File.WriteAllText(path, "someone else's");
        var recovery = AgentArchive.Recover(Profile);
        Assert.Equal(AgentOutcomeKind.Archived, Assert.Single(recovery.Outcomes).Kind);
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.All(foreign, path => Assert.Equal("someone else's", File.ReadAllText(path)));
        Assert.False(Directory.Exists(Results));
    }

    [Fact]
    public void ARecordThatIsNotOursIsReportedAndKept()
    {
        Save("txt", [1]);
        File.WriteAllText(CleanupRecord, "{}");
        var before = Digests(Path.GetDirectoryName(Results)!);
        Assert.Equal(1, AgentArchive.Recover(Profile).Remaining);
        Assert.Throws<InvalidDataException>(() => AgentArchive.Prepare(Profile, Id));
        Assert.False(AgentArchive.Confirm(Profile, Id));
        Assert.Equal(before, Digests(Path.GetDirectoryName(Results)!));
    }

    [Fact]
    public void AnInterruptedRemovalFinishesWithoutTouchingChangedOrUnrelatedFiles()
    {
        Save("txt", [1]);
        var replaced = Save("bin", [2]);
        var prepared = AgentArchive.Prepare(Profile, Id);
        Interrupt(prepared, "delete");
        File.Delete(Transcript);
        File.WriteAllBytes(replaced, [3]);
        File.Delete(Path.ChangeExtension(replaced, ".receipt"));
        var unrelated = Save("txt", [9]);
        using (new FileStream(unrelated, FileMode.Open, FileAccess.Read, FileShare.Read))
        {
            Assert.Equal(0, AgentArchive.Recover(Profile).Remaining);
            Assert.True(AgentArchive.Confirm(Profile, Id));
        }
        Assert.Equal(new[] { replaced, unrelated, Path.ChangeExtension(unrelated, ".receipt") }.Order(StringComparer.Ordinal),
            Directory.GetFileSystemEntries(Results).Order(StringComparer.Ordinal));
        Assert.False(File.Exists(CleanupRecord));
    }

    [Fact]
    public void AFileInUseKeepsTheRemovalPendingUntilItCloses()
    {
        var saved = Save("txt", [1]);
        Interrupt(AgentArchive.Prepare(Profile, Id), "delete");
        File.Delete(Transcript);
        using (new FileStream(saved, FileMode.Open, FileAccess.Read, FileShare.Read))
        {
            Assert.Equal(1, AgentArchive.Recover(Profile).Remaining);
            // The state may show the deletion already, but the file is not forgotten.
            Assert.False(AgentArchive.Confirm(Profile, Id));
            Assert.True(File.Exists(CleanupRecord));
        }
        Assert.Equal(0, AgentArchive.Recover(Profile).Remaining);
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.False(Directory.Exists(Results));
        Assert.False(File.Exists(CleanupRecord));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void AnInterruptedRestoreIsKeptOnlyWhenItsTranscriptWasPublished(bool published)
    {
        var saved = Save("txt", [1]);
        var receipt = Path.ChangeExtension(saved, ".receipt");
        var token = Guid.NewGuid().ToString("N");
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore", token);
        var stage = Path.Combine(Path.GetDirectoryName(Results)!, ".restore-" + token);
        Directory.CreateDirectory(stage);
        if (!published)
        {
            File.Move(receipt, Path.Combine(stage, Path.GetFileName(receipt)));
            File.Move(Transcript, Path.Combine(stage, Id + ".jsonl"));
        }
        var outcome = Assert.Single(AgentArchive.Recover(Profile).Outcomes);
        Assert.Equal(published ? AgentOutcomeKind.Restored : AgentOutcomeKind.Archived, outcome.Kind);
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.False(Directory.Exists(stage));
        Assert.Equal(published, File.Exists(saved) && File.Exists(receipt) && File.Exists(Transcript));
        Assert.Equal(published, Directory.Exists(Results));
        Assert.False(File.Exists(CleanupRecord));
    }

    [Fact]
    public void ARedirectedResultFolderIsNeitherReadNorRemoved()
    {
        var outside = Path.Combine(root, "outside");
        Save("txt", [1], folder: outside);
        var before = Digests(outside);
        Directory.Delete(Results);
        // Junctions need no special privilege, unlike symbolic links.
        using (var made = Process.Start(new ProcessStartInfo("cmd.exe", $"/d /c mklink /J \"{Results}\" \"{outside}\"") { CreateNoWindow = true })!)
        {
            made.WaitForExit();
            Assert.Equal(0, made.ExitCode);
        }
        try
        {
            Assert.Throws<IOException>(() => AgentArchive.Prepare(Profile, Id));
            Assert.Equal(before, Digests(outside));
            Assert.True(File.Exists(Transcript));
        }
        finally
        {
            Directory.Delete(Results);
        }
    }

    public void Dispose() => Directory.Delete(root, recursive: true);
}
