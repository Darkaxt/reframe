using System.IO.Compression;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>One saved-resource file with the content that was confirmed.</summary>
internal sealed record AgentMember(string Name, long Bytes, string Sha256);

/// <summary>
/// The saved tool results a conversation owns: tool-results/&lt;conversation&gt;/&lt;uuid&gt;.&lt;ext&gt; with its
/// &lt;uuid&gt;.receipt, written by rust/reframe-agent/src/resource_store.rs. The names only find a pair: its sealed
/// receipt must bind it to this conversation (AgentReceipt), or the whole operation is refused. Anything else in the
/// folder, such as LSP results without an extension or half a pair, is not owned: it is neither archived nor removed.
/// </summary>
internal static class AgentResources
{
    internal const string Root = "tool-results";
    private const string Receipt = "receipt";
    /// <summary>Rust keeps &lt;uuid&gt;.pending beside a pair until it is committed, and settles it when the chat is opened.</summary>
    private const string Uncommitted = "pending";

    // TYPES in resource_store.rs.
    private static readonly HashSet<string> Extensions = new(StringComparer.Ordinal)
    {
        "pdf", "json", "csv", "txt", "html", "md", "zip", "docx", "xlsx", "pptx", "doc", "xls",
        "mp3", "wav", "ogg", "mp4", "webm", "png", "jpg", "gif", "webp", "svg", "bin",
    };

    internal static HeldFolder? Open(string transcript, string id, bool create = false) =>
        HeldFolder.Open(Path.GetDirectoryName(transcript)!, [Root, id], create);

    /// <summary>The names of the complete pairs, in a fixed order. Refuses while files of an uncommitted save are there: only Rust can
    /// settle them. A marker alone is no save, as Rust completes it before it creates the files.</summary>
    internal static List<string> Names(HeldFolder? folder)
    {
        if (folder is null) return [];
        var names = Directory.EnumerateFileSystemEntries(folder.FullPath).Select(p => Path.GetFileName(p)).ToList();
        foreach (var marker in names.Where(name => name.Length > 37 && name[36] == '.' && Guid.TryParseExact(name[..36], "D", out _)
            && name[37..].Equals(Uncommitted, StringComparison.OrdinalIgnoreCase)))
            if (names.Any(name => name != marker && name.StartsWith(marker[..37], StringComparison.OrdinalIgnoreCase)))
                throw new IOException($"Saving a tool result of this chat was interrupted ({marker}). Resume the chat once so that it can recover, close it and try again. Nothing was changed.");
        return Pairs(names, strict: false);
    }

    /// <summary>The complete pairs with their content, each proven by its receipt to be this conversation's.</summary>
    internal static List<AgentMember> Snapshot(HeldFolder? folder, string id)
    {
        var names = Names(folder);
        var members = new List<AgentMember>();
        for (var i = 0; i < names.Count; i += 2)
        {
            using var data = HeldFile.Open(Path.Combine(folder!.FullPath, names[i]), deletable: false);
            using var receipt = HeldFile.Open(Path.Combine(folder.FullPath, names[i + 1]), deletable: false);
            var content = new AgentMember(names[i], data.Length, AgentArchive.Digest(data));
            AgentReceipt.Require(receipt, content, id);
            receipt.Position = 0;
            members.AddRange([content, new(names[i + 1], receipt.Length, AgentArchive.Digest(receipt))]);
        }
        return members;
    }

    /// <summary>Checks each confirmed file and its binding and, with a ZIP, stores the same bytes that were checked.</summary>
    internal static void Verify(HeldFolder? folder, IReadOnlyList<AgentMember> members, string id, ZipArchive? zip)
    {
        for (var i = 0; i < members.Count; i++)
        {
            var member = members[i];
            using var file = HeldFile.Open(Path.Combine(folder!.FullPath, member.Name), deletable: true);
            if (file.Length != member.Bytes) throw Changed();
            using var entry = zip?.CreateEntry(EntryName(id, member.Name)).Open();
            if (!AgentArchive.Matches(AgentArchive.Transfer(file, entry, member.Bytes), member.Sha256)) throw Changed();
            if (i % 2 == 0) continue;
            // Each receipt follows its data file, whose content was just checked.
            file.Position = 0;
            AgentReceipt.Require(file, members[i - 1], id);
        }
    }

    internal static InvalidDataException Changed() => new("Agent history changed after confirmation. Prepare it again.");

    private static string EntryName(string id, string name) => $"{Root}/{id}/{name}";

    /// <summary>The transcript and the complete pairs of exactly this conversation, or an error for any other content.</summary>
    internal static (ZipArchiveEntry Transcript, List<(string Name, ZipArchiveEntry Entry)> Members) Entries(ZipArchive zip, string id)
    {
        var entries = new Dictionary<string, ZipArchiveEntry>(StringComparer.Ordinal);
        foreach (var entry in zip.Entries)
            if (!entries.TryAdd(entry.FullName, entry)) throw Unexpected();
        if (!entries.Remove(id + ".jsonl", out var transcript)) throw Unexpected();
        var prefix = EntryName(id, "");
        if (entries.Keys.Any(name => !name.StartsWith(prefix, StringComparison.Ordinal))) throw Unexpected();
        return (transcript, [.. Pairs(entries.Keys.Select(name => name[prefix.Length..]), strict: true).Select(name => (name, entries[prefix + name]))]);

        static InvalidDataException Unexpected() => new("The archive does not contain exactly the expected agent history.");
    }

    internal static AgentMember Describe(string name, ZipArchiveEntry entry)
    {
        using var contents = entry.Open();
        return new(name, entry.Length, AgentArchive.Transfer(contents, null, entry.Length));
    }

    /// <summary>The stored pairs, each proven by its receipt to be this conversation's.</summary>
    internal static List<AgentMember> Describe(List<(string Name, ZipArchiveEntry Entry)> stored, string id)
    {
        var members = stored.Select(s => Describe(s.Name, s.Entry)).ToList();
        for (var i = 1; i < stored.Count; i += 2)
        {
            using var receipt = stored[i].Entry.Open();
            AgentReceipt.Require(receipt, members[i - 1], id);
        }
        return members;
    }

    internal static JsonArray ToJson(IEnumerable<AgentMember> members) =>
        new([.. members.Select(m => (JsonNode)ToJson(m))]);

    internal static JsonObject ToJson(AgentMember member) =>
        new() { ["name"] = member.Name, ["bytes"] = member.Bytes, ["sha256"] = member.Sha256 };

    internal static AgentMember MemberFromJson(JsonNode? node)
    {
        var member = new AgentMember((string)node!["name"]!, (long)node["bytes"]!, (string)node["sha256"]!);
        return member.Bytes >= 0 && member.Sha256.Length == 64 ? member
            : throw new InvalidDataException("The list of saved resources is not valid.");
    }

    /// <summary>Accepts only names this class would have written, so a manifest never selects another file.</summary>
    internal static List<AgentMember> FromJson(JsonNode? node)
    {
        try
        {
            var members = node!.AsArray().Select(MemberFromJson).ToList();
            if (!Pairs(members.Select(m => m.Name), strict: true).SequenceEqual(members.Select(m => m.Name)))
                throw new InvalidDataException("The list of saved resources is not valid.");
            return members;
        }
        catch (Exception e) when (e is InvalidOperationException or FormatException or NullReferenceException or ArgumentNullException)
        {
            throw new InvalidDataException("The list of saved resources is not valid.", e);
        }
    }

    /// <summary>Refuses a restore when any file of the same resource is there, whatever its extension, an uncommitted marker included.</summary>
    internal static void RequireAbsent(HeldFolder folder, IEnumerable<string> names)
    {
        var ids = names.Select(name => name[..36]).ToHashSet(StringComparer.OrdinalIgnoreCase);
        if (Directory.EnumerateFileSystemEntries(folder.FullPath).Select(p => Path.GetFileName(p))
            .Any(name => name.Length > 36 && name[36] == '.' && ids.Contains(name[..36])))
            throw new IOException("A saved resource already exists. Restore did not overwrite it.");
    }

    private static List<string> Pairs(IEnumerable<string> names, bool strict)
    {
        var found = new SortedDictionary<string, List<string>>(StringComparer.Ordinal);
        foreach (var name in names)
        {
            if (!Canonical(name))
            {
                if (strict) throw new InvalidDataException("Unexpected saved resource file name.");
                continue;
            }
            if (!found.TryGetValue(name[..36], out var files)) found[name[..36]] = files = [];
            files.Add(name);
        }
        var pairs = new List<string>();
        foreach (var (id, files) in found)
        {
            var receipt = $"{id}.{Receipt}";
            var data = files.Where(f => f != receipt).ToList();
            if (data.Count == 1 && files.Count == 2) pairs.AddRange([data[0], receipt]);
            // Rust writes one data file for each receipt, so several are not its work.
            else if (strict || files.Contains(receipt) && data.Count > 1)
                throw new InvalidDataException($"The saved resource {id} is incomplete or ambiguous.");
        }
        return pairs;
    }

    private static bool Canonical(string name) =>
        name.Length > 37 && name[36] == '.'
        && Guid.TryParseExact(name[..36], "D", out var id) && id.ToString("D") == name[..36]
        && (name[37..] == Receipt || Extensions.Contains(name[37..]));
}
