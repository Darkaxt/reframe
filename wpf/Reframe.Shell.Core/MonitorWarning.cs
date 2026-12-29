using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>A warning of the host's <c>monitor</c> service (version 2): a process a session started that seems to run
/// away (<c>cpu</c>, <c>scan</c>) or processes left after it ended (<c>leftover</c>); or of the shell itself: a finished
/// scheduled run's thread that cannot be deleted (<see cref="Undeleted"/>), or a page that sells something which a thread's client wanted to open
/// (<see cref="SalesPage"/>). Times are ms since 1970.</summary>
public sealed record MonitorWarning(string Id, string SessionId, string Kind, int Pid, string Name, string CommandLine,
    string Message, long Since, long At, int Processes)
{
    public const string Undeleted = "undeleted";
    public const string SalesPage = "page";

    /// <summary>The whole address of a page that was not opened. Shown is <see cref="CommandLine"/>: host and path, as the query can name
    /// the account.</summary>
    public string? Page { get; init; }

    /// <summary>It is about a process, which can be ended, in a thread that can be told.</summary>
    public bool OfProcess => Kind is not (Undeleted or SalesPage);

    public static MonitorWarning Of(UndeletedRun run) =>
        new($"{Undeleted}:{run.Id}", run.Id, Undeleted, 0, run.Name, "", run.Message, run.Since, run.Since, 0);

    /// <summary>The host's <c>SalesPage</c> hook (<c>{ url, page }</c>); null for anything but a web address. One id for a page of a
    /// thread, whatever its query.</summary>
    public static MonitorWarning? OfPage(string sessionId, string thread, JsonNode? asked, long now)
    {
        if (asked is not JsonObject o || Text(o["page"]) is not { Length: > 0 } page) return null;
        if (!Uri.TryCreate(Text(o["url"]), UriKind.Absolute, out var url) || url.Scheme is not ("https" or "http")) return null;
        if (page.Length > 200) page = page[..200] + "…";
        return new($"{SalesPage}:{sessionId}:{page}", sessionId, SalesPage, 0, thread, page,
            "This thread's client wanted to open a page that sells something. Reframe did not open it.", now, now, 0) { Page = url.AbsoluteUri };
    }

    static string? Text(JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) ? text : null;

    public static MonitorWarning? From(JsonNode? node)
    {
        if (node?["id"] is not { } id || node["sessionId"] is not { } session) return null;
        return new MonitorWarning((string)id!, (string)session!, (string?)node["kind"] ?? "", (int?)node["pid"] ?? 0,
            (string?)node["name"] ?? "", (string?)node["commandLine"] ?? "", (string?)node["message"] ?? "",
            (long?)node["since"] ?? 0, (long?)node["at"] ?? 0, (int?)node["processes"] ?? 0);
    }

    public static List<MonitorWarning> ParseList(JsonNode? result) =>
        (result?["warnings"]?.AsArray() ?? []).Select(From).OfType<MonitorWarning>().ToList();

    /// <summary>"High CPU", "Whole-disk search", "Left running".</summary>
    public string Title => Kind switch
    {
        "cpu" => "High CPU",
        "scan" => "Whole-disk search",
        "leftover" => "Left running",
        Undeleted => "Not deleted",
        SalesPage => "Page not opened",
        _ => "Warning",
    };

    /// <summary>What is typed into the thread for its agent: one line, then Enter.</summary>
    public string Note()
    {
        var command = CommandLine.Length == 0 ? "" : $" Command: {(CommandLine.Length > 300 ? CommandLine[..300] + "…" : CommandLine)}.";
        return $"[Reframe] Warning: {Message}.{command} Please check whether it is still needed and stop it if not.";
    }

    /// <summary>"12 min ago", "just now".</summary>
    public static string Ago(long ms, long now)
    {
        var minutes = (now - ms) / 60000;
        return minutes < 1 ? "just now" : minutes < 60 ? $"{minutes} min ago" : $"{minutes / 60} h {minutes % 60} min ago";
    }
}
