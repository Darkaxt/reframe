using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>One delivery at a time (docs/one-delivery-spec.md): what the thread tools send with a request that the host
/// checked (reframe-host's delivery.rs), and how the user reads it.</summary>
public static class Deliveries
{
    const string ToastPrefix = "delivery:";
    const string NotUsed = "No delivery changed";

    public static string RowLine(string? delivers) => string.IsNullOrWhiteSpace(delivers) ? "" : $"Delivers: {delivers.Trim()}";

    /// <summary>The notification of what <paramref name="thread"/> said of its deliveries in this request
    /// (<c>deliveryLines</c>: <c>{ kind, delivery, for, line }</c>), or null when it said nothing.</summary>
    public static (string Title, string Body)? Notice(JsonNode? payload, string thread)
    {
        if (payload is not JsonObject o || o["deliveryLines"] is not JsonArray lines) return null;
        var told = lines.OfType<JsonObject>().Select(Told).Where(t => t.Body != "").ToList();
        if (told.Count == 0) return null;
        // What changed gives the title, not what was said without effect.
        var changes = told.Where(t => t.Title != NotUsed).Select(t => t.Title).ToList();
        var title = changes.Count == 0 ? NotUsed : changes.Count == 1 ? changes[0] : "Deliveries changed";
        return ($"{title}: {thread}", string.Join("\n", told.Select(t => t.Body)));
    }

    static (string Title, string Body) Told(JsonObject line)
    {
        var said = Text(line["line"]);
        if (said == "") return ("", "");
        if (said.Length > 300) said = said[..300] + "…";
        var (delivery, other) = (Text(line["delivery"]), Text(line["for"]));
        if (Text(line["kind"]) == "unused") return (NotUsed, $"Said{(other == "" ? "" : $" for {other}")}, and not used:\n{said}");
        // The record could not be read: which one was open is not known.
        if (delivery == "") return ("Next delivery", $"{other} begins; the one before it is not known.\n{said}");
        return Text(line["kind"]) switch
        {
            "repair" => ("Repair goes first", $"{delivery} goes before {other}.\n{said}"),
            "owner" => ("Second delivery", $"{delivery} is open beside {other}.\n{said}"),
            _ => ("Delivery ended", $"{delivery} has ended; work for {other} goes on.\n{said}"),
        };
    }

    /// <summary>The workers (their ids) that a message gives to another delivery, each with that one.</summary>
    public static List<(string Worker, string Delivers)> Moved(JsonNode? payload) =>
        [.. (RecordOf(payload)?["events"] as JsonArray ?? []).OfType<JsonObject>()
            .Where(e => Text(e["event"]) == "worker").Select(e => (Text(e["id"]), Text(e["delivery"]))).Where(m => m.Item1 != "" && m.Item2 != "")];

    /// <summary>For the thread that asked, whose request went on.</summary>
    public static string NotRecorded(string why) => $"your last request was carried out, but its delivery was not recorded: {why}";

    static JsonObject? RecordOf(JsonNode? payload) => payload is JsonObject o ? o["deliveryRecord"] as JsonObject : null;

    /// <summary>The record that the host decides by (reframe-host's delivery/book.rs). Only the shell writes it.</summary>
    public const string RecordFile = "deliveries.jsonl";

    /// <summary>Records what became of a request that changes deliveries (<c>deliveryRecord</c>: <c>{ owner, at, request, events }</c>), as
    /// one line: its events once the thread is made or the message accepted, none when it was refused. Whether there was anything to record.
    /// When it cannot be written, the host is told by <see cref="TellNotWritten"/> that the request is done with all the same.</summary>
    public static bool Settle(JsonNode? payload, string owner, bool accepted, string profile)
    {
        if (RecordOf(payload) is not { } record || Text(record["owner"]) != owner) return false;
        var line = record.DeepClone();
        if (!accepted) line["events"] = new JsonArray();
        try
        {
            Append(line.ToJsonString(), profile);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TellNotWritten(Text(record["request"]));
            throw;
        }
        return true;
    }

    /// <summary>Signals the named event that the host made for the request before it sent it (delivery.rs), so that it waits for it no longer.
    /// It needs no disk. Without one (an older host, or it has ended) nobody waits for it.</summary>
    static void TellNotWritten(string request)
    {
        if (!EventWaitHandle.TryOpenExisting($@"Local\reframe-delivery-{request}", out var notWritten)) return;
        using (notWritten) notWritten.Set();
    }

    static void Append(string line, string profile)
    {
        // The host opens it now and then to see whether it can be written.
        using var file = new FileStream(Path.Combine(profile, RecordFile), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.ReadWrite | FileShare.Delete);
        var cutOff = false;
        if (file.Length > 0)
        {
            file.Seek(-1, SeekOrigin.End);
            cutOff = file.ReadByte() != '\n';
        }
        file.Seek(0, SeekOrigin.End);
        file.Write(System.Text.Encoding.UTF8.GetBytes($"{(cutOff ? "\n" : "")}{line}\n"));
    }

    /// <summary>A notification of its own: the thread's next one (done, waiting) does not replace it.</summary>
    public static string ToastId(string sessionId, long at) => $"{ToastPrefix}{at}:{sessionId}";

    /// <summary>The thread a clicked notification is about.</summary>
    public static string ThreadOfToast(string id) =>
        id.StartsWith(ToastPrefix, StringComparison.Ordinal) && id.IndexOf(':', ToastPrefix.Length) is > 0 and var end ? id[(end + 1)..] : id;

    static string Text(JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) ? text.Trim() : "";
}
