using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>What an operation did to a chat, for a state that does not show it yet.</summary>
public enum AgentOutcomeKind
{
    /// <summary>The chat is retired and its archive exists.</summary>
    Archived,
    /// <summary>The archive exists, but other history has since taken the chat's place: both stay.</summary>
    ArchivedBesideNewHistory,
    Deleted,
    Restored,
}

public sealed record AgentOutcome(AgentOutcomeKind Kind, ArchiveEntry Chat);

/// <summary>Remaining counts the conversations that are in use, or whose files or record cannot be settled yet.</summary>
public sealed record AgentRecovery(int Remaining, IReadOnlyList<AgentOutcome> Outcomes);

/// <summary>Kind is archive, delete or restore; Transcript is the confirmed or stored one.</summary>
internal sealed record AgentOperation(string Kind, string Token, AgentMember Transcript, List<AgentMember> Members, ArchiveEntry Chat);

/// <summary>
/// The record of an archive, deletion or restore: tool-results/&lt;conversation&gt;.cleanup.json, written completely
/// before live files change and kept until the state that shows the result is on disk (AgentArchive.Confirm).
/// The transcript decides how an interruption is settled: a removal deletes it first, a restore publishes it last.
/// Files go only when their content is the recorded one, never by name alone, and those an archive must replace only
/// while that archive is held and has its recorded content. Every caller holds the conversation's lock.
/// </summary>
internal static class AgentCleanup
{
    internal const string Archive = "archive", Delete = "delete", Restore = "restore";
    private const string Suffix = ".cleanup.json";

    private static string Sessions(string transcript) => Path.GetDirectoryName(transcript)!;

    private static string Record(string transcript, string id) =>
        Path.Combine(Sessions(transcript), AgentResources.Root, id + Suffix);

    private static string StageName(string token) => ".restore-" + token;

    internal static string ArchiveName(string id, string token) => $"agent-{id}-{token}.zip";

    /// <summary>A new folder for the files of this restore; an existing one is refused and left alone.</summary>
    internal static HeldFolder CreateStage(string transcript, string token) =>
        HeldFolder.CreateNew(Path.Combine(Sessions(transcript), AgentResources.Root), StageName(token));

    internal static void Begin(string transcript, string id, AgentOperation operation)
    {
        using var folder = HeldFolder.Open(Sessions(transcript), [AgentResources.Root], create: true);
        var text = JsonSerializer.SerializeToUtf8Bytes(new JsonObject
        {
            ["kind"] = operation.Kind,
            ["token"] = operation.Token,
            ["transcript"] = AgentResources.ToJson(operation.Transcript),
            ["members"] = AgentResources.ToJson(operation.Members),
            ["chat"] = ToJson(operation.Chat),
        });
        var temporary = Path.Combine(folder!.FullPath, $"{id}.{Guid.NewGuid():N}.tmp");
        using (var output = HeldFile.CreateNew(temporary))
        {
            output.Write(text);
            output.Flush(flushToDisk: true);
            HeldFile.Keep(output);
        }
        try
        {
            File.Move(temporary, Record(transcript, id), overwrite: false);
        }
        catch
        {
            Try(() => Remove(temporary, Convert.ToHexString(SHA256.HashData(text))));
            throw;
        }
    }

    /// <summary>What Settle found: the change a state must show, and why some files had to stay.</summary>
    internal sealed record Settled(AgentOutcome? Outcome, Exception? Failure, string RecordDigest);

    /// <summary>
    /// Finishes or rolls back the files of a recorded operation; null without one. The record itself stays. Held is the
    /// operation's archive when the caller has it open and checked. Without it the archive is checked and held here;
    /// while it is missing or different, nothing is removed and no outcome is reported.
    /// </summary>
    internal static Settled? Settle(string transcript, string id, FileStream? held = null)
    {
        if (!Exists(transcript, id)) return null;
        var (operation, digest) = Read(Record(transcript, id), id);
        var live = AgentArchive.Attributes(transcript) is not null;
        var whole = live && operation.Kind != Delete && StillWhole(transcript, id, operation);
        // The chat's own files are not all there, so the archive may be its only complete copy.
        if (operation.Kind == Delete || whole || held is not null) return Settle(transcript, id, operation, digest, live, whole);
        FileStream? archive = null;
        if (Try(() => archive = OpenArchive(operation.Chat)) is { } unavailable) return new(null, unavailable, digest);
        using (archive) return Settle(transcript, id, operation, digest, live, whole);
    }

    private static Settled Settle(string transcript, string id, AgentOperation operation, string digest, bool live, bool whole)
    {
        Exception? failure = null;
        void Attempt(Action action)
        {
            // Every file is tried; the first failure is the one to report.
            var problem = Try(action);
            failure ??= problem;
        }

        AgentOutcome? outcome;
        if (operation.Kind == Restore)
        {
            var kind = !live ? AgentOutcomeKind.Archived
                : whole ? AgentOutcomeKind.Restored : AgentOutcomeKind.ArchivedBesideNewHistory;
            outcome = new(kind, operation.Chat);
            RemoveStage(transcript, id, operation, Attempt);
        }
        else if (!live)
        {
            outcome = new(operation.Kind == Archive ? AgentOutcomeKind.Archived : AgentOutcomeKind.Deleted, operation.Chat);
        }
        else if (operation.Kind == Delete || whole)
        {
            // Interrupted before the transcript went: nothing live has changed, only the copy goes.
            outcome = null;
            if (operation.Kind == Archive) Attempt(() => RemoveArchive(operation.Chat));
        }
        else
        {
            outcome = new(AgentOutcomeKind.ArchivedBesideNewHistory, operation.Chat);
        }
        if (!live) RemoveMembers(transcript, id, operation.Members, Attempt);
        return new(outcome, failure, digest);
    }

    /// <summary>Refuses a new operation until the last one is complete and saved.</summary>
    internal static void RequireSettled(string transcript, string id)
    {
        if (Settle(transcript, id) is not { } settled) return;
        if (settled.Failure is { } failure)
            throw new IOException("The last change of this chat could not be finished yet: " + failure.Message, failure);
        if (settled.Outcome is not null)
            throw new IOException("The last change of this chat is not in Reframe's saved state yet. Restart Reframe and try again.");
        Drop(transcript, id, settled.RecordDigest);
    }

    /// <summary>Settles once more and removes the record when nothing is left to do.</summary>
    internal static bool Finish(string transcript, string id, FileStream? held = null)
    {
        var done = false;
        Try(() =>
        {
            if (Settle(transcript, id, held) is { } settled)
            {
                if (settled.Failure is not null) return;
                Drop(transcript, id, settled.RecordDigest);
            }
            done = true;
        });
        return done;
    }

    /// <summary>Removes the record of an operation that has not written any file.</summary>
    internal static void Abandon(string transcript, string id) =>
        Try(() => Drop(transcript, id, Read(Record(transcript, id), id).Digest));

    internal static void Drop(string transcript, string id, string digest) => Remove(Record(transcript, id), digest);

    internal static bool Exists(string transcript, string id)
    {
        var record = Record(transcript, id);
        AgentArchive.CheckAncestors(Path.GetDirectoryName(record)!);
        return AgentArchive.Attributes(record) is not null;
    }

    /// <summary>The conversations under this folder with a record.</summary>
    internal static List<string> Pending(string sessions)
    {
        var folder = Path.Combine(sessions, AgentResources.Root);
        AgentArchive.CheckAncestors(folder);
        if (AgentArchive.Attributes(folder) is null) return [];
        return [.. Directory.EnumerateFiles(folder, "*" + Suffix).Select(p => Path.GetFileName(p)[..^Suffix.Length])
            .Where(id => Guid.TryParseExact(id, "D", out var guid) && guid.ToString("D") == id)];
    }

    internal static Exception? Try(Action action)
    {
        try
        {
            action();
            return null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or InvalidDataException)
        {
            return e;
        }
    }

    private static void RemoveMembers(string transcript, string id, List<AgentMember> members, Action<Action> attempt)
    {
        string path;
        using (var folder = AgentResources.Open(transcript, id))
        {
            if (folder is null) return;
            path = folder.FullPath;
            foreach (var member in members) attempt(() => Remove(Path.Combine(path, member.Name), member.Sha256));
        }
        RemoveEmpty(path);
    }

    private static void RemoveStage(string transcript, string id, AgentOperation operation, Action<Action> attempt)
    {
        string path;
        using (var stage = HeldFolder.Open(Sessions(transcript), [AgentResources.Root, StageName(operation.Token)], create: false))
        {
            if (stage is null) return;
            path = stage.FullPath;
            foreach (var member in operation.Members) attempt(() => Remove(Path.Combine(path, member.Name), member.Sha256));
            attempt(() => Remove(Path.Combine(path, id + ".jsonl"), operation.Transcript.Sha256));
        }
        RemoveEmpty(path);
    }

    /// <summary>The recorded archive, which nobody can change, move or delete until the stream closes.</summary>
    private static FileStream OpenArchive(ArchiveEntry chat)
    {
        if (!Path.IsPathFullyQualified(chat.Archive))
            throw new InvalidDataException("The record of this chat's last change does not name its archive. Its files were left unchanged.");
        AgentArchive.CheckAncestors(Path.GetDirectoryName(chat.Archive) ?? chat.Archive);
        var file = HeldFile.Open(chat.Archive, deletable: false);
        try
        {
            if (AgentArchive.Matches(AgentArchive.Digest(file), chat.Sha256)) return file;
            throw new InvalidDataException($"{Path.GetFileName(chat.Archive)} is not the archive that was verified. The chat's files were left unchanged.");
        }
        catch
        {
            file.Dispose();
            throw;
        }
    }

    private static void RemoveArchive(ArchiveEntry chat)
    {
        if (AgentArchive.Attributes(Path.GetPathRoot(chat.Archive)!) is null)
            throw new IOException("The drive with the unfinished archive is not available.");
        AgentArchive.CheckAncestors(Path.GetDirectoryName(chat.Archive)!);
        Remove(chat.Archive, chat.Sha256);
    }

    /// <summary>Whether the live transcript still begins with the confirmed one: the engine only appends to it.</summary>
    private static bool StillWhole(string transcript, string id, AgentOperation operation) =>
        Continues(transcript, operation.Transcript) && MembersWhole(transcript, id, operation.Members);

    /// <summary>Whether every saved file is in place with its recorded content.</summary>
    internal static bool MembersWhole(string transcript, string id, List<AgentMember> members)
    {
        if (members.Count == 0) return true;
        using var folder = AgentResources.Open(transcript, id);
        if (folder is null) return false;
        foreach (var member in members)
        {
            var path = Path.Combine(folder.FullPath, member.Name);
            if (AgentArchive.Attributes(path) is null) return false;
            using var file = HeldFile.Open(path, deletable: false);
            if (file.Length != member.Bytes || !AgentArchive.Matches(AgentArchive.Digest(file), member.Sha256)) return false;
        }
        return true;
    }

    private static bool Continues(string transcript, AgentMember confirmed)
    {
        using var file = HeldFile.Open(transcript, deletable: false);
        return file.Length >= confirmed.Bytes
            && AgentArchive.Matches(AgentArchive.Transfer(file, null, confirmed.Bytes, toEnd: false), confirmed.Sha256);
    }

    private static JsonNode ToJson(ArchiveEntry chat) =>
        StateJson.Write(new AppState { Archives = [chat] })["archives"]![0]!.DeepClone();

    private static ArchiveEntry? ReadChat(JsonNode? chat)
    {
        // The state's own reader, so an entry keeps its form and its unknown fields.
        var state = StateJson.Write(AppState.CreateDefault());
        state["archives"] = new JsonArray(chat?.DeepClone());
        return StateParser.Parse(state.ToJsonString()).State?.Archives?.SingleOrDefault();
    }

    private static (AgentOperation Operation, string Digest) Read(string record, string id)
    {
        var invalid = $"{Path.GetFileName(record)} is not a valid cleanup record. It was left unchanged.";
        try
        {
            using var input = HeldFile.Open(record, deletable: false);
            var digest = AgentArchive.Digest(input);
            input.Position = 0;
            var json = JsonNode.Parse(input)!.AsObject();
            var operation = new AgentOperation((string)json["kind"]!, (string)json["token"]!,
                AgentResources.MemberFromJson(json["transcript"]), AgentResources.FromJson(json["members"]),
                ReadChat(json["chat"]) ?? throw new InvalidDataException(invalid));
            var chat = operation.Chat;
            if (operation.Kind is not (Archive or Delete or Restore)
                || !Guid.TryParseExact(operation.Token, "N", out var token) || token.ToString("N") != operation.Token
                || !string.Equals(chat.Id, id, StringComparison.OrdinalIgnoreCase)
                || operation.Kind == Archive && !(Path.IsPathFullyQualified(chat.Archive)
                    && Path.GetFileName(chat.Archive) == ArchiveName(id, operation.Token) && chat.Sha256.Length == 64))
                throw new InvalidDataException(invalid);
            return (operation, digest);
        }
        catch (Exception e) when (e is JsonException or InvalidOperationException or FormatException or NullReferenceException or ArgumentException)
        {
            throw new InvalidDataException(invalid, e);
        }
    }

    /// <summary>Deletes this file only when its content is the recorded one: anything put there since is someone else's.</summary>
    private static void Remove(string path, string digest)
    {
        if (AgentArchive.Attributes(path) is not { } attributes
            || (attributes & (FileAttributes.ReparsePoint | FileAttributes.Directory)) != 0) return;
        using var file = HeldFile.Open(path, deletable: true);
        if (AgentArchive.Matches(AgentArchive.Digest(file), digest)) HeldFile.Delete(file);
    }

    private static void RemoveEmpty(string folder)
    {
        try { Directory.Delete(folder, recursive: false); }
        catch (IOException) { /* Not empty or already gone. */ }
        catch (UnauthorizedAccessException) { /* An empty folder does no harm. */ }
    }
}
