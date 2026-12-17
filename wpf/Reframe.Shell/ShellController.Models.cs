using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>When a thread finishes a turn its transcript's tail is read (off the UI thread) for the model it last used
/// (ClaudeRegistry.LastModelIn); a thread whose model differs from its record's (a /model typed in the terminal or the chat
/// chip) has the record updated, so the next start keeps it instead of going back to the model it first started with.
/// Only the finished thread is read, once: a poll of every running transcript made the UI stutter.</summary>
sealed partial class ShellController
{
    readonly Dictionary<string, string> modelFiles = [];
    readonly HashSet<string> syncingModels = [];
    // The model each thread's transcript showed last, and the threads whose model a change of the defaults moved.
    readonly Dictionary<string, string> seenModels = [];
    readonly HashSet<string> movedByDefaults = [];
    // The same for the effort (EffortSync).
    readonly Dictionary<string, string> seenEfforts = [];
    readonly HashSet<string> effortMovedByDefaults = [];

    /// <summary>Settings' defaults changed: the threads that follow them take the new ones (at their next start).</summary>
    public void FollowDefaults(IReadOnlyDictionary<string, DialogDefaults> before)
    {
        var efforts = State.Sessions.ToDictionary(s => s.Key, s => s.Value.Launch.Effort);
        foreach (var (provider, old) in before)
            foreach (var (record, oldModel) in NewSession.FollowDefaults(State, provider, old, NewSession.DefaultsFor(State.Preferences, provider)))
            {
                if (oldModel != record.Launch.Model) movedByDefaults.Add(record.Id);
                if (efforts.GetValueOrDefault(record.Id) != record.Launch.Effort) effortMovedByDefaults.Add(record.Id);
                System.Diagnostics.Trace.WriteLine($"models: {record.Id} follows the new defaults ({record.Launch.Model ?? "default"}, {record.Launch.Effort ?? "default"}, {record.Launch.PermissionMode ?? "default"})");
            }
    }

    async Task SyncModelAsync(string sessionId)
    {
        if (Quitting || Fixture is not null || !State.Sessions.TryGetValue(sessionId, out var record)
            || record.Launch.UseRustAgent || !syncingModels.Add(sessionId)) return;
        try
        {
            var claudeId = record.ClaudeSessionId;
            var known = modelFiles.GetValueOrDefault(claudeId);
            var gemini = record.Launch.Provider == "gemini";
            var (file, model, effort) = await Task.Run(() =>
            {
                try
                {
                    var path = known ?? (gemini ? Antigravity.TranscriptFile(claudeId)
                        : ClaudeRegistry.TranscriptFile(ClaudeRegistry.Home(), claudeId));
                    // A Gemini thread's effort is part of agy's model id, which the model sync keeps.
                    var effort = path is null || gemini ? null : ModelBadge.ReadTail(path) is { } tail ? ModelBadge.FromTranscriptTail(tail)?.Effort : null;
                    return (path, path is null ? null : ClaudeRegistry.LastModelIn(path), effort);
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    return (known, (string?)null, (string?)null);
                }
            });
            if (file is not null) modelFiles[claudeId] = file;
            if (!State.Sessions.TryGetValue(sessionId, out record)) return;
            // A set_thread_model change not in the client yet: the turn's old model or effort is not the thread's.
            var (staleModel, staleEffort) = StaleAfterChange(sessionId, model, effort);
            if (effort is not null && !staleEffort) SyncEffort(record, effort);
            if (model is null || staleModel) return;
            if (Takeover.ProviderOfModel(model) is { } provider && provider != (record.Launch.Provider ?? "chatgpt")) return;
            var previous = seenModels.GetValueOrDefault(sessionId);
            seenModels[sessionId] = model;
            if (ModelSync.Changed(record.Launch.Model, model) is not { } next)
            {
                movedByDefaults.Remove(sessionId);
                return;
            }
            if (record.Launch.FollowsDefaults?.Contains("model") == true)
            {
                // A thread that follows the defaults keeps following them unless a /model was typed in it: a thread still
                // running the model it started with (before the defaults changed) is not that.
                var typed = previous is not null ? ModelSync.Changed(previous, model) is not null
                    : !movedByDefaults.Contains(sessionId) && !string.IsNullOrEmpty(record.Launch.Model);
                if (!typed) return;
                movedByDefaults.Remove(sessionId);
                NewSession.StopFollowing(record.Launch, "model");
            }
            System.Diagnostics.Trace.WriteLine($"models: {sessionId} runs {next} (record said {record.Launch.Model ?? "default"})");
            record.Launch.Model = next;
            // The model shows in no list: saving is enough, without redrawing the windows' lists.
            Save();
        }
        finally
        {
            syncingModels.Remove(sessionId);
        }
    }

    /// <summary>An /effort typed in the thread (its last turn ran with another effort) becomes the record's, as a /model does.</summary>
    void SyncEffort(SessionRecord record, string effort)
    {
        var previous = seenEfforts.GetValueOrDefault(record.Id);
        seenEfforts[record.Id] = effort;
        var next = EffortSync.Changed(record.Launch.Effort, previous, effort, effortMovedByDefaults.Contains(record.Id));
        if (previous is not null || next is not null) effortMovedByDefaults.Remove(record.Id);
        if (next is null) return;
        NewSession.StopFollowing(record.Launch, "effort");
        System.Diagnostics.Trace.WriteLine($"models: {record.Id} runs with {next} effort (record said {record.Launch.Effort ?? "default"})");
        record.Launch.Effort = next;
        Save();
        foreach (var window in windows.Values) window.ModelChanged(record.Id);
    }

    // ---------- which models there are (ModelCatalog) ----------

    static readonly TimeSpan CatalogEvery = TimeSpan.FromHours(24);
    static readonly HttpClient CatalogClient = new() { Timeout = TimeSpan.FromSeconds(5) };
    static string CatalogFile => Path.Combine(App.ProfileDir, ModelCatalog.FileName);
    DispatcherTimer? catalogTimer;
    bool catalogRefreshing;
    // The agy asked for its models, while it runs: quitting ends it (the maintenance stop expects no other child).
    static Process? catalogAgy;

    void StopModelCatalog()
    {
        catalogTimer?.Stop();
        try
        {
            catalogAgy?.Kill(entireProcessTree: true);
        }
        catch (Exception e)
        {
            // Already gone, or part of its tree could not be ended (AggregateException): the quit goes on.
            if (e is not InvalidOperationException) System.Diagnostics.Trace.WriteLine($"models: the agy asked for models was not ended: {e.Message}");
        }
    }

    /// <summary>The catalog saved last is used at once; agy and the proxy are asked again now and once a day (checked
    /// hourly, so a sleeping machine catches up when it wakes).</summary>
    void StartModelCatalog()
    {
        if (Fixture is not null) return;
        ModelCatalog.Current = ModelCatalog.Load(CatalogFile);
        catalogTimer = new DispatcherTimer(DispatcherPriority.Background) { Interval = TimeSpan.FromHours(1) };
        catalogTimer.Tick += (_, _) =>
        {
            if (ModelCatalog.Current is not { } c || DateTimeOffset.UtcNow - c.CheckedAt >= CatalogEvery) _ = RefreshModelCatalogAsync();
        };
        catalogTimer.Start();
        _ = RefreshModelCatalogAsync();
    }

    /// <summary>Asks both sources off the UI thread; a source that fails keeps what it gave before. Never throws.</summary>
    async Task RefreshModelCatalogAsync()
    {
        if (Quitting || catalogRefreshing) return;
        catalogRefreshing = true;
        try
        {
            var gemini = Task.Run(AgyModelsAsync);
            var openAi = ProxyModelsAsync();
            var (g, o) = (await gemini, await openAi);
            var before = ModelCatalog.Current;
            var next = new ModelCatalogData(g.Count > 0 ? g : before?.Gemini ?? [], o.Count > 0 ? o : before?.OpenAi ?? [], DateTimeOffset.UtcNow);
            ModelCatalog.Current = next;
            await Task.Run(() => ModelCatalog.Save(CatalogFile, next));
            Trace.WriteLine($"models: catalog has {next.Gemini.Count} agy ids{(g.Count == 0 ? " (kept: agy gave none)" : "")}, {next.OpenAi.Count} proxy ids{(o.Count == 0 ? " (kept: the proxy gave none)" : "")}");
        }
        catch (Exception e)
        {
            Trace.WriteLine($"models: catalog not refreshed: {e.Message}");
        }
        finally
        {
            catalogRefreshing = false;
        }
    }

    /// <summary><c>agy models</c>: hidden, stdin closed, auto-update off (agy takes "true", not "1"; spawn_plan does the same), in
    /// the user's folder, killed with its tree after a minute. No ids when agy is missing or fails.</summary>
    static async Task<List<string>> AgyModelsAsync()
    {
        if (ModelCatalog.FindAgy(Environment.GetEnvironmentVariable, File.Exists) is not { } agy)
        {
            Trace.WriteLine("models: agy not found; Gemini models stay as they were");
            return [];
        }
        var start = new ProcessStartInfo(agy)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            WorkingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
        };
        start.ArgumentList.Add("models");
        start.Environment["AGY_CLI_DISABLE_AUTO_UPDATE"] = "true";
        try
        {
            using var process = Process.Start(start);
            if (process is null) return [];
            catalogAgy = process;
            process.StandardInput.Close();
            var output = process.StandardOutput.ReadToEndAsync();
            var errors = process.StandardError.ReadToEndAsync();
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
            try
            {
                await process.WaitForExitAsync(timeout.Token);
            }
            catch (OperationCanceledException)
            {
                try { process.Kill(entireProcessTree: true); } catch (InvalidOperationException) { }
                Trace.WriteLine("models: agy models did not answer within a minute; ended");
                return [];
            }
            var ids = ModelCatalog.ParseAgy(await output);
            if (process.ExitCode != 0 || ids.Count == 0)
                Trace.WriteLine($"models: agy models exited {process.ExitCode} with {ids.Count} ids: {(await errors).Trim()}");
            return process.ExitCode == 0 ? ids : [];
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or IOException)
        {
            Trace.WriteLine($"models: agy models could not run: {e.Message}");
            return [];
        }
        finally
        {
            catalogAgy = null;
        }
    }

    /// <summary>The proxy's /v1/models (where the ChatGPT threads' settings point, else its usual address). None when it is down.</summary>
    static async Task<List<string>> ProxyModelsAsync()
    {
        var url = ProxyUrl() is { } health ? new Uri(health, "/v1/models") : new Uri("http://127.0.0.1:8317/v1/models");
        try
        {
            return ModelCatalog.ParseOpenAi(await CatalogClient.GetStringAsync(url));
        }
        catch (Exception e) when (e is HttpRequestException or TaskCanceledException)
        {
            Trace.WriteLine($"models: {url} did not answer: {e.Message}");
            return [];
        }
    }
}
