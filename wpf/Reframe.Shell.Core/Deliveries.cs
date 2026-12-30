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

    /// <summary>The ids of the workers that a message gives to another delivery (<c>deliveryOf</c>), and that delivery.</summary>
    public static (IReadOnlyList<string> Workers, string Delivers) Moved(JsonNode? payload) =>
        payload is JsonObject o && o["deliveryOf"] is JsonArray ids && Text(o["delivers"]) is { Length: > 0 } delivers
            ? ([.. ids.Select(Text).Where(id => id != "")], delivers)
            : ([], "");

    /// <summary>The host reads it beside its record of deliveries (reframe-host's delivery/book.rs). Only the shell writes it.</summary>
    public const string WithdrawnFile = "deliveries-withdrawn.txt";

    /// <summary>The request was refused after all: what it said of deliveries does not count. Whether there was anything to withdraw.</summary>
    public static bool Withdraw(JsonNode? payload, string profile)
    {
        if (payload is not JsonObject o || Text(o["deliveryRequest"]) is not { Length: > 0 and <= 100 } id || id.Any(char.IsWhiteSpace)) return false;
        File.AppendAllText(Path.Combine(profile, WithdrawnFile), id + "\n");
        return true;
    }

    /// <summary>A notification of its own: the thread's next one (done, waiting) does not replace it.</summary>
    public static string ToastId(string sessionId, long at) => $"{ToastPrefix}{at}:{sessionId}";

    /// <summary>The thread a clicked notification is about.</summary>
    public static string ThreadOfToast(string id) =>
        id.StartsWith(ToastPrefix, StringComparison.Ordinal) && id.IndexOf(':', ToastPrefix.Length) is > 0 and var end ? id[(end + 1)..] : id;

    static string Text(JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) ? text.Trim() : "";
}
