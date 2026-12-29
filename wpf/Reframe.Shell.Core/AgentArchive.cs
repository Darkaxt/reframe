using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>
/// Archives, deletes and restores a profile-local Reframe Agent transcript with the saved tool results it owns
/// (docs/agent-resources.md R7/R15), not provider history. Without saved results the ZIP holds only the transcript.
/// </summary>
public static class AgentArchive
{
    public static PreparedHistory Prepare(string profile, string conversation)
    {
        var (id, path) = Transcript(profile, conversation);
        RequireFile(path);
        using var sessionLock = AcquireLock(path);
        AgentCleanup.RequireSettled(path, id);
        using var folder = AgentResources.Open(path, id);
        using var source = OpenRead(path);
        var members = AgentResources.Snapshot(folder, id);
        return new PreparedHistory(id, path, Digest(source), "agent", 1 + members.Count, source.Length + members.Sum(m => m.Bytes),
            new JsonObject { ["members"] = AgentResources.ToJson(members) });
    }

    /// <summary>
    /// Settles the files of interrupted archives, deletions and restores of the wanted conversations that are not in use,
    /// and says what the state must show. Once that state is on disk, Confirm ends each of them.
    /// </summary>
    public static AgentRecovery Recover(string profile, Func<string, bool>? wanted = null)
    {
        var remaining = 0;
        var outcomes = new List<AgentOutcome>();
        foreach (var id in AgentCleanup.Pending(Path.Combine(Path.GetFullPath(profile), "agent-sessions")))
        {
            if (wanted is not null && !wanted(id)) continue;
            var failure = AgentCleanup.Try(() =>
            {
                var path = Transcript(profile, id).Path;
                using var sessionLock = AcquireLock(path);
                if (AgentCleanup.Settle(path, id) is not { } settled) return;
                if (settled.Outcome is { } outcome) outcomes.Add(outcome);
                else if (settled.Failure is null) AgentCleanup.Drop(path, id, settled.RecordDigest);
                if (settled.Failure is not null) remaining++;
            });
            if (failure is not null) remaining++;
        }
        return new(remaining, outcomes);
    }

    /// <summary>
    /// The state with this chat's last change is on disk: its record goes. False when it had to stay, because a file is
    /// still in use or the archive is not available as recorded; a later Recover then settles it again.
    /// </summary>
    public static bool Confirm(string profile, string conversation)
    {
        var (id, path) = Transcript(profile, conversation);
        var done = false;
        AgentCleanup.Try(() =>
        {
            using var sessionLock = AcquireLock(path);
            done = AgentCleanup.Finish(path, id);
        });
        return done;
    }

    /// <summary>
    /// With the chat's entry, the association of chat and archive is recorded before the transcript goes, and kept until
    /// Confirm. Without one the caller tracks nothing and the record ends here.
    /// </summary>
    public static (string Archive, string Sha256)? Retire(string profile, PreparedHistory prepared, string? archiveRoot, ArchiveEntry? chat = null)
    {
        var (id, path) = Transcript(profile, prepared.Id);
        var members = AgentResources.FromJson(prepared.Raw["members"]);
        var transcript = new AgentMember(id, prepared.Bytes - members.Sum(m => m.Bytes), prepared.Sha256.ToLowerInvariant());
        var entry = chat ?? new ArchiveEntry { Id = id };
        if (prepared.Operation != "agent" || prepared.Files != 1 + members.Count || transcript.Bytes < 0 ||
            !string.Equals(entry.Id, id, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals(path, prepared.Plan, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("The prepared history does not match this agent session.");

        RequireFile(path);
        using var sessionLock = AcquireLock(path);
        AgentCleanup.RequireSettled(path, id);
        var operation = new AgentOperation(archiveRoot is null ? AgentCleanup.Delete : AgentCleanup.Archive,
            Guid.NewGuid().ToString("N"), transcript, members, entry);
        var recorded = false;
        var removed = false;
        FileStream? archive = null;
        try
        {
            try
            {
                using var folder = AgentResources.Open(path, id);
                using var source = HeldFile.Open(path, deletable: true);
                if (source.Length != transcript.Bytes || !Matches(Digest(source), transcript.Sha256) ||
                    !AgentResources.Names(folder).SequenceEqual(members.Select(m => m.Name)))
                    throw AgentResources.Changed();
                if (archiveRoot is null) AgentResources.Verify(folder, members, id, zip: null);
                else archive = WriteArchive(archiveRoot, operation, source, folder);

                // The record names the verified archive before the archive is kept, and both before live history goes.
                AgentCleanup.Begin(path, id, operation);
                recorded = true;
                if (archive is not null) HeldFile.Keep(archive);
                HeldFile.Delete(source);
                removed = true;
            }
            catch when (!removed && recorded)
            {
                archive?.Dispose();
                AgentCleanup.Finish(path, id);
                throw;
            }
            // The chat is retired from here on. A saved file that cannot go yet stays recorded:
            // reporting a failure now would hide the archive. The archive stays held until every original is gone.
            if (chat is null) AgentCleanup.Finish(path, id, archive);
            else AgentCleanup.Try(() => AgentCleanup.Settle(path, id, archive));
        }
        finally
        {
            archive?.Dispose();
        }
        return archiveRoot is null ? null : (entry.Archive, entry.Sha256);
    }

    /// <summary>The verified ZIP, still marked for deletion: it goes with this process unless it is kept.</summary>
    private static FileStream WriteArchive(string archiveRoot, AgentOperation operation, FileStream source, HeldFolder? folder)
    {
        var root = Path.GetFullPath(archiveRoot);
        EnsureDirectory(root);
        var (id, entry) = (operation.Transcript.Name, operation.Chat);
        entry.Archive = Path.Combine(root, AgentCleanup.ArchiveName(id, operation.Token));
        var output = HeldFile.CreateNew(entry.Archive);
        try
        {
            using (var zip = new ZipArchive(output, ZipArchiveMode.Create, leaveOpen: true))
            {
                source.Position = 0;
                using (var contents = zip.CreateEntry(id + ".jsonl").Open()) source.CopyTo(contents);
                AgentResources.Verify(folder, operation.Members, id, zip);
            }
            output.Flush(flushToDisk: true);
            output.Position = 0;
            entry.Sha256 = Digest(output);
            output.Position = 0;
            VerifyArchive(output, operation);
            return output;
        }
        catch
        {
            output.Dispose();
            throw;
        }
    }

    /// <summary>With awaitConfirm the restore stays recorded until Confirm, so a crash before the state is saved loses nothing.</summary>
    public static void Restore(string profile, ArchiveEntry entry, bool awaitConfirm = false)
    {
        var (id, path) = Transcript(profile, entry.Id);
        using var archive = OpenRead(Path.GetFullPath(entry.Archive));
        if (!Matches(Digest(archive), entry.Sha256))
            throw new InvalidDataException("The agent archive checksum does not match.");
        archive.Position = 0;
        using var zip = new ZipArchive(archive, ZipArchiveMode.Read, leaveOpen: true);
        var (transcript, stored) = AgentResources.Entries(zip, id);
        // Reads everything once before anything is written.
        var operation = new AgentOperation(AgentCleanup.Restore, Guid.NewGuid().ToString("N"), AgentResources.Describe(id, transcript),
            AgentResources.Describe(stored, id), entry);

        EnsureDirectory(Path.GetDirectoryName(path)!);
        using var sessionLock = AcquireLock(path);
        AgentCleanup.RequireSettled(path, id);
        if (Attributes(path) is not null)
            throw new IOException("Agent history already exists. Restore did not overwrite it.");

        var recorded = false;
        var staged = false;
        var published = false;
        try
        {
            using var folder = stored.Count > 0 ? AgentResources.Open(path, id, create: true) : null;
            if (folder is not null) AgentResources.RequireAbsent(folder, stored.Select(s => s.Name));
            AgentCleanup.Begin(path, id, operation);
            recorded = true;
            using var stage = AgentCleanup.CreateStage(path, operation.Token);
            staged = true;
            // One file at a time, each held from its first byte until it has its final name.
            foreach (var (member, (_, contents)) in operation.Members.Zip(stored))
                using (var file = Extract(contents, stage, member.Name, member))
                    HeldFile.Publish(file, Path.Combine(folder!.FullPath, member.Name));
            using (var file = Extract(transcript, stage, id + ".jsonl", operation.Transcript))
            {
                // The saved files are not held any more, so they are checked again right before the transcript follows.
                if (!AgentCleanup.MembersWhole(path, id, operation.Members))
                    throw new IOException("A saved resource was changed while the chat was being restored. The archive was kept.");
                // Rust opens the conversation only through its transcript, so this publishes everything at once.
                HeldFile.Publish(file, path);
                published = true;
            }
        }
        finally
        {
            // By now the folders are released, so the cleanup can also remove those that are empty.
            // The archive that was checked above is still held.
            if (recorded && !staged) AgentCleanup.Abandon(path, id);
            else if (recorded && !published) AgentCleanup.Finish(path, id, archive);
        }

        // Only what is in place now counts as restored. Otherwise the record stays, and Recover finds out what is there.
        AgentCleanup.Settled? settled = null;
        var failure = AgentCleanup.Try(() => settled = AgentCleanup.Settle(path, id, archive));
        if (settled?.Outcome?.Kind != AgentOutcomeKind.Restored)
            throw new IOException("The restored chat could not be confirmed: " + (failure?.Message ?? "its files were changed meanwhile.")
                + " The archive was kept. Reframe checks the chat again at its next start.", failure);
        if (!awaitConfirm && settled.Failure is null) AgentCleanup.Try(() => AgentCleanup.Drop(path, id, settled.RecordDigest));
    }

    /// <summary>The complete, verified file, held and still marked for deletion: it goes with its stream unless it is published.</summary>
    private static FileStream Extract(ZipArchiveEntry entry, HeldFolder stage, string name, AgentMember expected)
    {
        var output = HeldFile.CreateNew(Path.Combine(stage.FullPath, name));
        try
        {
            using var contents = entry.Open();
            if (!Matches(Transfer(contents, output, expected.Bytes), expected.Sha256))
                throw new InvalidDataException("The stored history did not match the archive.");
            output.Flush(flushToDisk: true);
            return output;
        }
        catch
        {
            output.Dispose();
            throw;
        }
    }

    private static void VerifyArchive(Stream archive, AgentOperation operation)
    {
        using var zip = new ZipArchive(archive, ZipArchiveMode.Read, leaveOpen: true);
        var id = operation.Transcript.Name;
        var (transcript, stored) = AgentResources.Entries(zip, id);
        if (AgentResources.Describe(id, transcript) != operation.Transcript ||
            !stored.Select(s => AgentResources.Describe(s.Name, s.Entry)).SequenceEqual(operation.Members))
            throw new InvalidDataException("The archive did not match the confirmed history.");
    }

    private static (string Id, string Path) Transcript(string profile, string conversation)
    {
        if (!Guid.TryParseExact(conversation, "D", out var guid))
            throw new ArgumentException("Expected an agent conversation GUID.", nameof(conversation));
        var id = guid.ToString("D");
        return (id, Path.Combine(Path.GetFullPath(profile), "agent-sessions", id + ".jsonl"));
    }

    private static FileStream AcquireLock(string path)
    {
        var lockPath = Path.ChangeExtension(path, ".lock");
        CheckAncestors(Path.GetDirectoryName(lockPath)!);
        if (Attributes(lockPath) is { } attributes) CheckKind(attributes, directory: false);
        // On Windows this denies the Rust writer's write-open, and cannot be acquired
        // while Rust has its write handle open (including before it takes its fs2 lock).
        // Leave the lock file in place, as the Rust writer does.
        return new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.Write, FileShare.None);
    }

    private static FileStream OpenRead(string path)
    {
        RequireFile(path);
        return new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
    }

    private static void RequireFile(string path)
    {
        CheckAncestors(Path.GetDirectoryName(path)!);
        CheckKind(Attributes(path) ?? throw new FileNotFoundException("Agent history or archive is missing."), directory: false);
    }

    private static void EnsureDirectory(string path)
    {
        CheckAncestors(path);
        Directory.CreateDirectory(path);
        CheckAncestors(path);
    }

    internal static void CheckAncestors(string path)
    {
        // Walk from the root so attributes are never queried through an identified link.
        var chain = new Stack<string>();
        for (string? part = Path.TrimEndingDirectorySeparator(path); part is not null; part = Path.GetDirectoryName(part))
            chain.Push(part);
        foreach (var part in chain)
            if (Attributes(part) is { } attributes) CheckKind(attributes, directory: true);
    }

    internal static FileAttributes? Attributes(string path)
    {
        try { return File.GetAttributes(path); }
        catch (FileNotFoundException) { return null; }
        catch (DirectoryNotFoundException) { return null; }
    }

    internal static void CheckKind(FileAttributes attributes, bool directory)
    {
        if ((attributes & FileAttributes.ReparsePoint) != 0 || attributes.HasFlag(FileAttributes.Directory) != directory)
            throw new IOException("Agent history paths must not use links or unexpected file types.");
    }

    internal static string Digest(Stream stream) => Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();
    internal static bool Matches(string actual, string expected) => string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase);

    /// <summary>The digest of exactly this many bytes; with toEnd the source must end there.</summary>
    internal static string Transfer(Stream source, Stream? target, long expectedBytes, bool toEnd = true)
    {
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        var buffer = new byte[64 * 1024];
        var remaining = expectedBytes;
        while (remaining > 0)
        {
            var read = source.Read(buffer, 0, (int)Math.Min(buffer.Length, remaining));
            if (read == 0) throw new InvalidDataException("The stored content is truncated.");
            hash.AppendData(buffer, 0, read);
            target?.Write(buffer, 0, read);
            remaining -= read;
        }
        if (toEnd && source.ReadByte() != -1) throw new InvalidDataException("The stored content exceeds its declared size.");
        return Convert.ToHexString(hash.GetHashAndReset()).ToLowerInvariant();
    }
}
