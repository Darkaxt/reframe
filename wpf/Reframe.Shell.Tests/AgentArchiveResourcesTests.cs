using System.Diagnostics;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>
/// Synthetic saved tool results (docs/agent-resources.md R7/R15) with receipts sealed as resource_store.rs seals them.
/// Receipts written by Rust itself go through the same code in rust/reframe-agent/src/resource_store/tests/archive_test.rs.
/// </summary>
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

    private string Save(string ext, byte[] bytes, string? id = null, string? folder = null, string session = Id)
    {
        id ??= Guid.NewGuid().ToString();
        var path = Path.Combine(folder ?? Results, $"{id}.{ext}");
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllBytes(path, bytes);
        File.WriteAllBytes(Path.ChangeExtension(path, ".receipt"), Seal(Receipt(session, id, ext, bytes)));
        return path;
    }

    /// <summary>Binding::receipt in resource_store.rs.</summary>
    private static string Receipt(string session, string id, string ext, byte[] bytes, string kind = "content",
        string tool = "ReadMcpResourceTool", string servers = "[\"docs\"]") =>
        string.Join('\n', "reframe-mcp-result-2", session, id, ext, kind, tool, bytes.Length,
            Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant(), servers);

    /// <summary>vault::crypt: DPAPI for this Windows account, without a description or extra entropy.</summary>
    private static byte[] Seal(string text)
    {
        var plain = Encoding.UTF8.GetBytes(text);
        var pin = GCHandle.Alloc(plain, GCHandleType.Pinned);
        try
        {
            var input = new Blob { Size = plain.Length, Data = pin.AddrOfPinnedObject() };
            Assert.True(CryptProtectData(ref input, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, 1, out var output));
            var content = new byte[output.Size];
            Marshal.Copy(output.Data, content, 0, content.Length);
            Marshal.FreeHGlobal(output.Data); // LocalFree
            return content;
        }
        finally
        {
            pin.Free();
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Blob
    {
        public int Size;
        public IntPtr Data;
    }

    [DllImport("crypt32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptProtectData(ref Blob input, IntPtr description, IntPtr entropy, IntPtr reserved, IntPtr prompt, uint flags, out Blob output);

    /// <summary>The archive of the live chat as it is now, under the name an operation with this token gives it.</summary>
    private ArchiveEntry ZipLive(string token)
    {
        Directory.CreateDirectory(ArchiveRoot);
        var path = Path.Combine(ArchiveRoot, $"agent-{Id}-{token}.zip");
        using (var zip = ZipFile.Open(path, ZipArchiveMode.Create))
        {
            zip.CreateEntryFromFile(Transcript, Id + ".jsonl");
            foreach (var file in Directory.GetFiles(Results)) zip.CreateEntryFromFile(file, $"tool-results/{Id}/{Path.GetFileName(file)}");
        }
        return Entry(path);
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
        var token = Guid.NewGuid().ToString("N");
        var stored = ZipLive(token);
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore", token, stored.Archive, stored.Sha256);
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
        var stored = ZipLive(token);
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore", token, stored.Archive, stored.Sha256);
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
        var stored = ZipLive(token);
        Interrupt(AgentArchive.Prepare(Profile, Id), "restore", token, stored.Archive, stored.Sha256);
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

    [Theory]
    [InlineData("archive", "missing")]
    [InlineData("archive", "damaged")]
    [InlineData("archive", "replaced")]
    [InlineData("archive", "being written")]
    [InlineData("restore", "missing")]
    [InlineData("restore", "damaged")]
    [InlineData("restore", "replaced")]
    [InlineData("restore", "being written")]
    public void WithoutItsVerifiedArchiveAnInterruptedOperationRemovesAndReportsNothing(string kind, string problem)
    {
        Save("txt", [1, 2, 3]);
        Save("bin", RandomNumberGenerator.GetBytes(100_000));
        var owned = Digests(Results);
        var token = Guid.NewGuid().ToString("N");
        var stored = ZipLive(token);
        Interrupt(AgentArchive.Prepare(Profile, Id), kind, token, stored.Archive, stored.Sha256);
        if (kind == "restore")
        {
            var stage = Path.Combine(Path.GetDirectoryName(Results)!, ".restore-" + token);
            Directory.CreateDirectory(stage);
            File.Move(Transcript, Path.Combine(stage, Id + ".jsonl"));
        }
        else File.Delete(Transcript);
        var before = Digests(Path.Combine(Profile, "agent-sessions"));

        var good = File.ReadAllBytes(stored.Archive);
        FileStream? writer = null;
        if (problem == "missing") File.Delete(stored.Archive);
        if (problem == "damaged") File.WriteAllBytes(stored.Archive, [.. good[..^1], (byte)(good[^1] ^ 1)]);
        if (problem == "replaced") File.WriteAllText(stored.Archive, "someone else's");
        if (problem == "being written") writer = new FileStream(stored.Archive, FileMode.Open, FileAccess.Write, FileShare.ReadWrite);
        using (writer)
        {
            var recovery = AgentArchive.Recover(Profile);
            Assert.Equal(1, recovery.Remaining);
            Assert.Empty(recovery.Outcomes);
            Assert.False(AgentArchive.Confirm(Profile, Id));
        }
        var after = Digests(Path.Combine(Profile, "agent-sessions"));
        // Taking the conversation's lock may leave its empty lock file.
        after.Remove(Id + ".lock");
        before.Remove(Id + ".lock");
        Assert.Equal(before, after);

        File.WriteAllBytes(stored.Archive, good);
        var settled = AgentArchive.Recover(Profile);
        Assert.Equal(0, settled.Remaining);
        Assert.Equal(AgentOutcomeKind.Archived, Assert.Single(settled.Outcomes).Kind);
        Assert.False(Directory.Exists(Results));
        Assert.True(AgentArchive.Confirm(Profile, Id));
        Assert.False(File.Exists(CleanupRecord));
        AgentArchive.Restore(Profile, stored);
        Assert.Equal(Original, File.ReadAllText(Transcript));
        Assert.Equal(owned, Digests(Results));
    }

    [Fact]
    public void ARestoredFileCannotBeReplacedBeforeItHasItsFinalNameAndReplacesNothing()
    {
        // The same steps Restore takes for each file, stopped between writing and naming it.
        var held = typeof(AgentArchive).Assembly.GetType("Reframe.Shell.Core.HeldFile", throwOnError: true)!;
        T Method<T>(string name) where T : Delegate =>
            held.GetMethod(name, BindingFlags.Static | BindingFlags.NonPublic)!.CreateDelegate<T>();
        var create = Method<Func<string, FileStream>>("CreateNew");
        var publish = Method<Action<FileStream, string>>("Publish");
        var staged = Path.Combine(root, "staged");
        var other = Path.Combine(root, "other");
        var target = Path.Combine(Results, "target");
        File.WriteAllText(other, "someone else's");

        using (var file = create(staged))
        {
            file.Write([1, 2, 3]);
            file.Flush(flushToDisk: true);
            void Refused(Action action) => Assert.True(Record.Exception(action) is IOException or UnauthorizedAccessException);
            Refused(() => File.WriteAllText(staged, "replaced"));
            Refused(() => File.Move(staged, staged + ".away"));
            Refused(() => File.Move(other, staged, overwrite: true));
            publish(file, target);
            Assert.False(File.Exists(staged));
            Refused(() => File.WriteAllText(target, "replaced"));
            Refused(() => File.Move(other, target, overwrite: true));
        }
        Assert.Equal(new byte[] { 1, 2, 3 }, File.ReadAllBytes(target));

        using (var file = create(staged))
        {
            file.Write([4]);
            Assert.ThrowsAny<IOException>(() => publish(file, other));
        }
        Assert.Equal("someone else's", File.ReadAllText(other));
        Assert.False(File.Exists(staged));
    }

    [Fact]
    public void AResultReplacedDuringTheRestoreIsKeptAndTheChatIsNotReportedRestored()
    {
        // The first pair is published while the large one after it still has to be extracted.
        const string first = "00000000-2345-4678-9abc-def012345678";
        Save("txt", [1], first);
        Save("bin", RandomNumberGenerator.GetBytes(48 * 1024 * 1024), Resource);
        var stored = ZipLive(Guid.NewGuid().ToString("N"));
        File.Delete(Transcript);
        Directory.Delete(Results, recursive: true);

        var target = Path.Combine(Results, first + ".txt");
        var replaced = false;
        var stop = false;
        using var started = new ManualResetEventSlim();
        var other = new Thread(() =>
        {
            started.Set();
            while (!replaced && !Volatile.Read(ref stop))
            {
                try
                {
                    // Opens only an existing file, so it never gets in the way of the restore.
                    using var file = new FileStream(target, FileMode.Truncate, FileAccess.Write, FileShare.None);
                    file.Write("someone else's"u8);
                    replaced = true;
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    Thread.Yield();
                }
            }
        }) { IsBackground = true };
        other.Start();
        started.Wait();
        var error = Record.Exception(() => AgentArchive.Restore(Profile, stored, awaitConfirm: true));
        Volatile.Write(ref stop, true);
        other.Join();

        Assert.True(replaced);
        Assert.IsType<IOException>(error);
        Assert.False(File.Exists(Transcript));
        Assert.Equal(new[] { target }, Directory.GetFileSystemEntries(Results));
        Assert.Equal("someone else's", File.ReadAllText(target));
        Assert.Empty(AgentArchive.Recover(Profile).Outcomes);
        Assert.False(File.Exists(CleanupRecord));
        Assert.Empty(Directory.GetDirectories(Path.GetDirectoryName(Results)!, ".restore-*"));

        File.Delete(target);
        AgentArchive.Restore(Profile, stored);
        Assert.Equal(new byte[] { 1 }, File.ReadAllBytes(target));
        Assert.Equal(Original, File.ReadAllText(Transcript));
    }

    [Theory]
    [InlineData("archive")]
    [InlineData("restore")]
    public void AMissingArchiveIsNotReportedBesideNewHistory(string kind)
    {
        var saved = Save("txt", [1]);
        var token = Guid.NewGuid().ToString("N");
        var stored = ZipLive(token);
        Interrupt(AgentArchive.Prepare(Profile, Id), kind, token, stored.Archive, stored.Sha256);
        File.WriteAllText(Transcript, "other history");
        File.Delete(stored.Archive);
        var recovery = AgentArchive.Recover(Profile);
        Assert.Equal(1, recovery.Remaining);
        Assert.Empty(recovery.Outcomes);
        Assert.Equal("other history", File.ReadAllText(Transcript));
        Assert.Equal(new byte[] { 1 }, File.ReadAllBytes(saved));
        Assert.True(File.Exists(CleanupRecord));
    }

    /// <summary>A pair with valid names whose receipt does not bind it to this conversation as it is.</summary>
    private void SaveForeign(string problem)
    {
        byte[] bytes = [1, 2, 3];
        var other = Guid.NewGuid().ToString();
        var path = Save("txt", bytes, Resource, session: problem == "other conversation" ? other : Id);
        var receipt = Path.ChangeExtension(path, ".receipt");
        void Write(string text) => File.WriteAllBytes(receipt, Seal(text));
        switch (problem)
        {
            case "other conversation": break;
            case "other identifier": Write(Receipt(Id, other, "txt", bytes)); break;
            case "other extension": File.Move(path, Path.ChangeExtension(path, ".md")); break;
            case "same size": File.WriteAllBytes(path, [1, 2, 4]); break;
            case "other size": File.WriteAllBytes(path, [1, 2, 3, 4]); break;
            case "not sealed": File.WriteAllText(receipt, Receipt(Id, Resource, "txt", bytes)); break;
            case "damaged seal":
                var content = File.ReadAllBytes(receipt);
                content[^1] ^= 1;
                File.WriteAllBytes(receipt, content);
                break;
            case "empty": File.WriteAllBytes(receipt, []); break;
            case "too large": File.WriteAllBytes(receipt, new byte[64 * 1024 + 1]); break;
            case "other magic": Write(Receipt(Id, Resource, "txt", bytes).Replace("result-2", "pending-2")); break;
            case "other kind": Write(Receipt(Id, Resource, "txt", bytes, kind: "other")); break;
            case "other tool": Write(Receipt(Id, Resource, "txt", bytes, tool: "mcp__other__run")); break;
            case "no servers": Write(Receipt(Id, Resource, "txt", bytes, servers: "[]")); break;
            case "unsorted servers": Write(Receipt(Id, Resource, "txt", bytes, servers: "[\"b\",\"a\"]")); break;
            case "trailing text": Write(Receipt(Id, Resource, "txt", bytes) + "\n"); break;
            default: throw new ArgumentException(problem);
        }
    }

    public static TheoryData<string> Foreign => new()
    {
        "other conversation", "other identifier", "other extension", "same size", "other size", "not sealed", "damaged seal",
        "empty", "too large", "other magic", "other kind", "other tool", "no servers", "unsorted servers", "trailing text",
    };

    [Theory]
    [MemberData(nameof(Foreign))]
    public void APairThatIsNotBoundToThisConversationIsNeverRetired(string problem)
    {
        Save("bin", [9]);
        SaveForeign(problem);
        var before = Digests(Results);
        Assert.Throws<InvalidDataException>(() => AgentArchive.Prepare(Profile, Id));

        // A manifest that names the pair with its present content does not make it ours either.
        var members = new JsonArray([.. Directory.GetFiles(Results).Order(StringComparer.Ordinal)
            .GroupBy(p => Path.GetFileNameWithoutExtension(p))
            .SelectMany(pair => pair.OrderBy(p => p.EndsWith(".receipt", StringComparison.Ordinal)))
            .Select(p => (JsonNode)new JsonObject
            {
                ["name"] = Path.GetFileName(p), ["bytes"] = new FileInfo(p).Length, ["sha256"] = before[Path.GetFileName(p)].ToLowerInvariant(),
            })]);
        var prepared = new PreparedHistory(Id, Transcript, Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(Transcript))), "agent",
            1 + members.Count, Original.Length + members.Sum(m => (long)m!["bytes"]!), new JsonObject { ["members"] = members });
        foreach (var target in new[] { ArchiveRoot, null })
        {
            var error = Assert.Throws<InvalidDataException>(() => AgentArchive.Retire(Profile, prepared, target));
            Assert.Contains(Resource, error.Message);
        }
        Assert.Equal(before, Digests(Results));
        Assert.Equal(Original, File.ReadAllText(Transcript));
        Assert.False(File.Exists(CleanupRecord));
        Assert.Empty(Directory.GetFiles(ArchiveRoot));
    }

    [Theory]
    [MemberData(nameof(Foreign))]
    public void AnArchiveWithAPairThatIsNotBoundToThisConversationWritesNothing(string problem)
    {
        SaveForeign(problem);
        var stored = ZipLive(Guid.NewGuid().ToString("N"));
        File.Delete(Transcript);
        Directory.Delete(Results, recursive: true);
        Assert.Contains(Resource, Assert.Throws<InvalidDataException>(() => AgentArchive.Restore(Profile, stored)).Message);
        Assert.Empty(Digests(Path.Combine(Profile, "agent-sessions")));
        Assert.True(File.Exists(stored.Archive));
    }

    [Theory]
    [InlineData("ReadMcpResourceTool", "content", "[\"docs\"]")]
    [InlineData("ListMcpResourcesTool", "output", "[\"a\\\"b\\\\c\\u0001\\t\",\"docs & <more>\",\"\u00e9\"]")]
    [InlineData("mcp__docs__run-it_2", "output", "[\"docs\"]")]
    public void EveryFormOfReceiptThatRustWritesIsAccepted(string tool, string kind, string servers)
    {
        var path = Save("txt", [1, 2, 3], Resource);
        File.WriteAllBytes(Path.ChangeExtension(path, ".receipt"), Seal(Receipt(Id, Resource, "txt", [1, 2, 3], kind, tool, servers)));
        var before = Digests(Results);
        var (archive, _) = AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), ArchiveRoot)!.Value;
        AgentArchive.Restore(Profile, Entry(archive));
        Assert.Equal(before, Digests(Results));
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
