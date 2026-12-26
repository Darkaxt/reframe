using System.IO;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The Stages pane's toolbar button beside Disk, its wiring to the shell's threads and profile, and its
/// diagnostic visual capture from <c>tools/visual/fixtures/stages.json</c>.</summary>
public partial class MainWindow
{
    readonly StagesPane stages = new(StageReads.Shared) { Visibility = Visibility.Collapsed };
    Button? stagesButton;

    Button StagesButton()
    {
        var button = ToolbarButton("stages", "Stages", "Stages: where every project stands");
        button.Click += (_, _) => ShowStages(stages.Visibility != Visibility.Visible);
        stagesButton = button;
        return button;
    }

    void AddStages(Grid workspace)
    {
        Grid.SetColumn(stages, 1);
        Panel.SetZIndex(stages, 3);
        workspace.Children.Add(stages);
        stages.StagesDir = () => Path.Combine(App.ProfileDir, "stages");
        stages.ThreadName = id => state.Sessions.TryGetValue(id, out var s)
            ? StateValues.SessionLabel(s.Name, s.ClaudeName, s.Cwd) : null;
        stages.CanShow = CanShow;
        stages.ThreadShown += id =>
        {
            ShowStages(false);
            ShowSession(id);
        };
        Closed += (_, _) => stages.Close();
    }

    void ShowStages(bool show)
    {
        if (show)
        {
            overview.Visibility = Visibility.Collapsed;
            disk.Visibility = Visibility.Collapsed;
        }
        stages.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        PanesChanged();
    }

    /// <summary>--diag-capture with tools/visual/fixtures/stages.json: synthetic stages data without calling gh.</summary>
    async Task CaptureStagesAsync(HwndSource popup, string dir, string fixtureFile)
    {
        var now = DateTimeOffset.UtcNow;
        var rootNode = JsonNode.Parse(File.ReadAllText(fixtureFile))!["stages"]!.AsObject();
        var (snapshots, threadNames, attemptMinutesAgo) = ParseStagesFixture(rootNode, now);
        stages.ThreadName = id => threadNames.GetValueOrDefault(id);
        stages.CanShow = id => threadNames.ContainsKey(id);
        stages.SetFixtureData(snapshots, now.AddMinutes(-attemptMinutesAgo), now);
        ShowStages(true);
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, root, dir, "stages");
    }

    public static (List<StageRepoSnapshot> Snapshots, Dictionary<string, string> Threads, int AttemptMinutesAgo)
        ParseStagesFixture(JsonObject fixture, DateTimeOffset now)
    {
        var threads = new Dictionary<string, string>(StringComparer.Ordinal);
        if (fixture["threads"] is JsonObject threadMap)
            foreach (var (k, v) in threadMap)
                if (v?.GetValue<string>() is { } name) threads[k] = name;

        var attemptMinutesAgo = fixture["attemptMinutesAgo"]?.GetValue<int>() ?? 2;
        var snapshots = new List<StageRepoSnapshot>();
        foreach (var node in fixture["repositories"]?.AsArray() ?? [])
        {
            if (node is not JsonObject r) continue;
            var repo = r["repo"]!.GetValue<string>();
            var error = r["error"]?.GetValue<string>();
            var readMinutesAgo = r["readMinutesAgo"]?.GetValue<int>();
            DateTimeOffset? readAt = readMinutesAgo is { } m ? now.AddMinutes(-m) : null;
            StageRepoData? data = null;
            if (r["data"] is JsonObject d)
            {
                var active = (d["active"]?.AsArray() ?? []).OfType<JsonObject>().Select(i => ParseFixtureItem(i, now)).ToList();
                var blocked = (d["blocked"]?.AsArray() ?? []).OfType<JsonObject>().Select(i => ParseFixtureItem(i, now)).ToList();
                var bugs = (d["bugs"]?.AsArray() ?? []).OfType<JsonObject>()
                    .Select(b => new StageBug(b["number"]!.GetValue<int>(), b["title"]!.GetValue<string>(), b["url"]!.GetValue<string>()))
                    .ToList();
                data = new StageRepoData(
                    d["nameWithOwner"]!.GetValue<string>(),
                    active,
                    blocked,
                    d["notStartedCount"]?.GetValue<int>() ?? 0,
                    d["openBugCount"]?.GetValue<int>() ?? bugs.Count,
                    bugs);
            }
            snapshots.Add(new StageRepoSnapshot(repo, data, readAt, error));
        }
        return (snapshots, threads, attemptMinutesAgo);
    }

    static StageItem ParseFixtureItem(JsonObject i, DateTimeOffset now)
    {
        var hoursAgo = i["hoursAgo"]?.GetValue<double>() ?? 1;
        return new StageItem(
            i["number"]!.GetValue<int>(),
            i["title"]!.GetValue<string>(),
            i["url"]!.GetValue<string>(),
            i["milestone"]?.GetValue<string>(),
            i["next"]?.GetValue<string>(),
            i["waitingFor"]?.GetValue<string>(),
            now.AddHours(-hoursAgo),
            i["ownerThreadId"]?.GetValue<string>());
    }
}
