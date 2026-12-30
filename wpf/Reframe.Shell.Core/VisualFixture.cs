using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>
/// A visual parity fixture (tools/visual/fixtures/*.json): the same sessions, past chats and outside claudes as a test
/// of e2e/visual-reference.spec.ts sets up for Electron, so that <c>--diag-capture</c> renders the same session list
/// (through <see cref="SessionListBuilder"/>, as live data would go). Times are relative to the moment it is loaded;
/// folders are <c>&lt;home&gt;\projects\&lt;project&gt;</c> as in the Electron fixture.
/// </summary>
public sealed class VisualFixture
{
    public required AppState State { get; init; }
    /// <summary>Each session's status, by reframe session id (demo-claude's scenes set them in Electron).</summary>
    public required Dictionary<string, string> Statuses { get; init; }
    /// <summary>What the sessions keep running of their own, by session id.</summary>
    public Dictionary<string, IReadOnlyList<RunningWork>> Work { get; init; } = [];
    /// <summary>The error each session's last turn ended in, by session id.</summary>
    public Dictionary<string, TurnFailure> TurnFailures { get; init; } = [];
    public required List<RunningClaude> Running { get; init; }
    public required MemoryTranscriptSource Transcripts { get; init; }
    /// <summary>The sessions the capture host runs (their tiles show terminals; the others the ended card), and the
    /// thread a single window shows.</summary>
    public required List<string> Hosted { get; init; }
    public string? Selected { get; init; }
    public required double Now { get; init; }
    /// <summary>The quota the Coordinator reported (Electron's capture sets it through its test hook), none by default.</summary>
    public List<ProviderQuota> Quota { get; init; } = [];
    /// <summary>Running WSL distributions with their past chats (Linux folders), and the stopped ones reframe knows.</summary>
    public List<WslSource> Wsl { get; init; } = [];
    public List<string> WslStopped { get; init; } = [];
    /// <summary>The chats (labels) the capture selects with Ctrl+click, in order.</summary>
    public List<string> Select { get; init; } = [];
    /// <summary>The sessions of a terminal window dropped on the window, as the takeover dialog offers them (Electron's
    /// capture sends the same request); none by default.</summary>
    public List<ForeignCandidate> Takeover { get; init; } = [];

    public ListSources Sources() => new()
    {
        State = State,
        StatusOf = r => Statuses.GetValueOrDefault(r.Id, "ended"),
        Running = Running,
        Transcripts = Transcripts,
        Wsl = Wsl,
        WslStopped = WslStopped,
    };

    public static VisualFixture Load(string file, string home, double now) => Parse(File.ReadAllText(file), home, now);

    public static VisualFixture Parse(string json, string home, double now)
    {
        const double Second = 1000, Hour = 3600 * Second;
        var root = JsonNode.Parse(json)!.AsObject();
        string Folder(JsonNode n) => Path.Combine(home, "projects", (string)n["project"]!);
        var state = new AppState { Preferences = new Preferences { Language = "en" } };
        var statuses = new Dictionary<string, string>();
        var work = new Dictionary<string, IReadOnlyList<RunningWork>>();
        var failures = new Dictionary<string, TurnFailure>();
        var tiles = new List<LayoutNode>();
        var dock = new List<DockEntry>();
        foreach (var s in root["sessions"]?.AsArray() ?? [])
        {
            var id = (string)s!["id"]!;
            var ended = (bool?)s["ended"] ?? false;
            state.Sessions[id] = new SessionRecord
            {
                Id = id,
                ClaudeSessionId = (string)s["claudeSessionId"]!,
                Cwd = Folder(s),
                Name = (string?)s["name"],
                Lifecycle = ended ? "ended" : "open",
                CreatedAt = now - 5 * Hour,
                LastActiveAt = now - ((double?)s["usedSecondsAgo"] ?? 0) * Second,
                Used = true,
            };
            if (s["work"] is JsonArray own)
                work[id] = RunningWork.Parse(new JsonObject
                {
                    ["sessionId"] = id,
                    ["work"] = new JsonArray([.. own.Select((w, i) => new JsonObject
                    {
                        ["id"] = $"{id}-{i}", ["kind"] = (string?)w!["kind"], ["description"] = (string?)w["description"], ["command"] = (string?)w["command"],
                        ["since"] = (long)(now - (double)w["minutesAgo"]! * 60 * Second),
                        ["until"] = w["minutesLeft"] is null ? null : (long)(now + (double)w["minutesLeft"]! * 60 * Second),
                    })]),
                })!.Value.Work;
            if (TurnFailure.From(s["turnError"]) is { } failure) failures[id] = failure;
            statuses[id] = (string?)s["status"] ?? (ended ? "ended" : "idle");
            if ((bool?)s["docked"] == true) dock.Add(new DockTile { SessionId = id });
            else if ((bool?)s["inWindow"] ?? true) tiles.Add(new TileNode { SessionId = id });
        }
        var window = WindowState.Empty("visual-window");
        window.SidebarOpen = true;
        window.ViewMode = (string?)root["viewMode"];
        window.Dock = dock;
        // The window as state.json has it (Electron's capture builds the same layout), else the open sessions in a row.
        static System.Text.Json.JsonElement Element(JsonNode n) => System.Text.Json.JsonDocument.Parse(n.ToJsonString()).RootElement;
        if (root["dock"] is JsonArray dockJson) window.Dock = [.. dockJson.Select(d => StateParser.DockOf(Element(d!)))];
        window.Layout = root["layout"] is JsonNode layoutJson ? StateParser.LayoutOf(Element(layoutJson)) : tiles.Count switch
        {
            0 => null,
            1 => tiles[0],
            _ => new SplitNode { Id = "visual-split", Dir = "row", Children = tiles, Sizes = tiles.Select(_ => 100.0 / tiles.Count).ToList() },
        };
        state.Windows = [window];

        var transcripts = new List<TranscriptItem>();
        var pinned = new List<string>();
        foreach (var p in root["past"]?.AsArray() ?? [])
        {
            var id = (string)p!["id"]!;
            transcripts.Add(new TranscriptItem(id, now - ((double?)p["hoursAgo"] ?? 0) * Hour, Folder(p), (string?)p["title"]));
            if ((bool?)p["pinned"] == true) pinned.Add(SidebarChats.ChatKey(id));
        }
        if (pinned.Count > 0) state.PinnedChats = pinned;
        foreach (var h in root["hidden"]?.AsArray() ?? [])
            state.HiddenThreads.Add(new HiddenThread
            {
                ClaudeSessionId = (string)h!["id"]!, Label = (string?)h["title"] ?? "", Cwd = Folder(h),
                HiddenAt = now - ((double?)h["hoursAgo"] ?? 0) * Hour,
            });
        var quota = (root["quota"]?.AsArray() ?? []).Select(q => new ProviderQuota((string)q!["source"]!,
            (q["windows"]?.AsArray() ?? []).Select(w => new QuotaWindow((string)w!["id"]!, (double?)w["minutes"],
                (double?)w["usedPercent"] ?? 0, w["resetsInHours"] is null ? null : now + (double)w["resetsInHours"]! * Hour)).ToList(), now)).ToList();

        var running = (root["running"]?.AsArray() ?? []).Select(r => new RunningClaude(
            (int?)r!["pid"] ?? 0, (string)r["id"]!, Folder(r), (string?)r["name"])).ToList();

        var wsl = (root["wsl"]?.AsArray() ?? []).Select(w => new WslSource((string)w!["distro"]!, new MemoryTranscriptSource(
            (w["past"]?.AsArray() ?? []).Select(p => new TranscriptItem((string)p!["id"]!, now - ((double?)p["hoursAgo"] ?? 0) * Hour,
                (string?)p["cwd"], (string?)p["title"]))), @"\\wsl.localhost")).ToList();
        var wslStopped = (root["wslStopped"]?.AsArray() ?? []).Select(d => (string)d!).ToList();
        if (wsl.Count > 0 || wslStopped.Count > 0)
        {
            state.Preferences.LookInWsl = true;
            state.WslDistros = [.. wsl.Select(w => w.Distro), .. wslStopped];
        }
        foreach (var a in root["archives"]?.AsArray() ?? [])
            (state.Archives ??= []).Add(new ArchiveEntry
            {
                Id = (string)a!["id"]!, Label = (string?)a["title"] ?? "", Cwd = Folder(a), Provider = (string?)a["provider"] ?? "chatgpt",
                Archive = $@"D:\Reframe\archives\{(string)a["id"]!}.zip", Sha256 = new string('0', 64), Operation = $@"D:\Reframe\archives\operations\{(string)a["id"]!}",
            });
        var takeover = (root["takeover"]?.AsArray() ?? []).Select(t => new ForeignCandidate(
            (string)t!["id"]!, Folder(t), (string?)t["name"], (bool?)t["preselected"] ?? false)).ToList();

        return new VisualFixture
        {
            Wsl = wsl,
            WslStopped = wslStopped,
            Select = (root["select"]?.AsArray() ?? []).Select(t => (string)t!).ToList(),
            Takeover = takeover,
            State = state,
            Statuses = statuses,
            Work = work,
            TurnFailures = failures,
            Running = running,
            Transcripts = new MemoryTranscriptSource(transcripts),
            Hosted = (root["hosted"]?.AsArray() ?? []).Select(t => (string)t!).ToList(),
            Selected = (string?)root["selected"],
            Now = now,
            Quota = quota,
        };
    }
}
