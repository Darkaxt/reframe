using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>Archives only the profile-local Reframe Agent transcript, not provider history.</summary>
public static class AgentArchive
{
    public static PreparedHistory Prepare(string profile, string conversation)
    {
        var (id, path) = Transcript(profile, conversation);
        RequireFile(path);
        using var sessionLock = AcquireLock(path);
        using var source = OpenRead(path);
        return new PreparedHistory(id, path, Digest(source), "agent", 1, source.Length, new JsonObject());
    }

    public static (string Archive, string Sha256)? Retire(string profile, PreparedHistory prepared, string? archiveRoot)
    {
        var (id, path) = Transcript(profile, prepared.Id);
        if (prepared.Operation != "agent" || prepared.Files != 1 ||
            !string.Equals(path, prepared.Plan, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("The prepared history does not match this agent session.");

        RequireFile(path);
        using var sessionLock = AcquireLock(path);
        string? archive = null;
        FileStream? verifiedArchive = null;
        try
        {
            string? digest = null;
            using (var source = OpenRead(path))
            {
                if (source.Length != prepared.Bytes || !Matches(Digest(source), prepared.Sha256))
                    throw new InvalidDataException("Agent history changed after confirmation. Prepare it again.");

                if (archiveRoot is not null)
                {
                    var root = Path.GetFullPath(archiveRoot);
                    EnsureDirectory(root);
                    var candidate = Path.Combine(root, $"agent-{id}-{Guid.NewGuid():N}.zip");
                    using (var output = new FileStream(candidate, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    {
                        archive = candidate;
                        using (var zip = new ZipArchive(output, ZipArchiveMode.Create, leaveOpen: true))
                        using (var entry = zip.CreateEntry(id + ".jsonl").Open())
                        {
                            source.Position = 0;
                            source.CopyTo(entry);
                        }
                        output.Flush(flushToDisk: true);
                    }

                    verifiedArchive = OpenRead(archive!);
                    digest = Digest(verifiedArchive);
                    verifiedArchive.Position = 0;
                    using var zipRead = new ZipArchive(verifiedArchive, ZipArchiveMode.Read, leaveOpen: true);
                    var stored = ExactEntry(zipRead, id);
                    using var contents = stored.Open();
                    if (stored.Length != prepared.Bytes ||
                        !Matches(Transfer(contents, null, prepared.Bytes), prepared.Sha256))
                        throw new InvalidDataException("The archived transcript did not match the confirmed history.");
                }
            }

            // The sibling lock stays held across closing the reader and removing the transcript.
            RequireFile(path);
            File.Delete(path);
            return archive is null ? null : (archive, digest!);
        }
        catch
        {
            verifiedArchive?.Dispose();
            if (archive is not null) RemoveIncomplete(archive);
            throw;
        }
        finally
        {
            verifiedArchive?.Dispose();
        }
    }

    public static void Restore(string profile, ArchiveEntry entry)
    {
        var (id, path) = Transcript(profile, entry.Id);
        using var archive = OpenRead(Path.GetFullPath(entry.Archive));
        if (!Matches(Digest(archive), entry.Sha256))
            throw new InvalidDataException("The agent archive checksum does not match.");
        archive.Position = 0;
        using var zip = new ZipArchive(archive, ZipArchiveMode.Read, leaveOpen: true);
        var stored = ExactEntry(zip, id);

        var directory = Path.GetDirectoryName(path)!;
        EnsureDirectory(directory);
        using var sessionLock = AcquireLock(path);
        if (Attributes(path) is not null)
            throw new IOException("Agent history already exists. Restore did not overwrite it.");

        var temporary = Path.Combine(directory, $".restore-{Guid.NewGuid():N}.tmp");
        var created = false;
        try
        {
            using (var output = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                created = true;
                using var contents = stored.Open();
                Transfer(contents, output, stored.Length);
                output.Flush(flushToDisk: true);
            }
            File.Move(temporary, path, overwrite: false);
            created = false;
        }
        finally
        {
            if (created) RemoveIncomplete(temporary);
        }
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

    private static void CheckAncestors(string path)
    {
        // Walk from the root so attributes are never queried through an identified link.
        var chain = new Stack<string>();
        for (string? part = Path.TrimEndingDirectorySeparator(path); part is not null; part = Path.GetDirectoryName(part))
            chain.Push(part);
        foreach (var part in chain)
            if (Attributes(part) is { } attributes) CheckKind(attributes, directory: true);
    }

    private static FileAttributes? Attributes(string path)
    {
        try { return File.GetAttributes(path); }
        catch (FileNotFoundException) { return null; }
        catch (DirectoryNotFoundException) { return null; }
    }

    private static void CheckKind(FileAttributes attributes, bool directory)
    {
        if ((attributes & FileAttributes.ReparsePoint) != 0 || attributes.HasFlag(FileAttributes.Directory) != directory)
            throw new IOException("Agent history paths must not use links or unexpected file types.");
    }

    private static ZipArchiveEntry ExactEntry(ZipArchive zip, string id)
    {
        if (zip.Entries.Count != 1 || zip.Entries[0].FullName != id + ".jsonl")
            throw new InvalidDataException("The archive does not contain exactly the expected agent transcript.");
        return zip.Entries[0];
    }

    private static string Digest(Stream stream) => Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();
    private static bool Matches(string actual, string expected) => string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase);

    private static string Transfer(Stream source, Stream? target, long expectedBytes)
    {
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        var buffer = new byte[64 * 1024];
        var remaining = expectedBytes;
        while (remaining > 0)
        {
            var read = source.Read(buffer, 0, (int)Math.Min(buffer.Length, remaining));
            if (read == 0) throw new InvalidDataException("The archived transcript is truncated.");
            hash.AppendData(buffer, 0, read);
            target?.Write(buffer, 0, read);
            remaining -= read;
        }
        if (source.ReadByte() != -1) throw new InvalidDataException("The archived transcript exceeds its declared size.");
        return Convert.ToHexString(hash.GetHashAndReset()).ToLowerInvariant();
    }

    private static void RemoveIncomplete(string path)
    {
        try { File.Delete(path); }
        catch (IOException) { /* Preserve the original operation error. */ }
        catch (UnauthorizedAccessException) { /* Preserve the original operation error. */ }
    }
}
