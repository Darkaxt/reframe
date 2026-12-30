using System.IO;
using System.Text.Json.Nodes;
using System.Windows;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Session control as src/main/app.ts and sessions.ts do it: New session (createSession), Resume, Take over and
/// Start fresh (restartSession, startOrTakeOver), opening an ended session from the list, and the host's spawn events.
/// A start asks the host for its spawn plan (<c>launch.spawnPlan</c>: claude, arguments, environment, hook settings),
/// writes the settings file and sends <c>spawn</c>; what keeps it from starting (folder gone, no claude, no transcript,
/// running in another terminal) is the error its tile shows (<see cref="ErrorOf"/>).
/// </summary>
sealed partial class ShellController
{
    readonly Dictionary<string, string> startErrors = [];
    /// <summary>Sessions on their way to a start, so a second click does not start one twice (startsPending).</summary>
    readonly HashSet<string> startsPending = [];
    int instances;

    /// <summary>Why the session's last start failed (tile.error.*), or null.</summary>
    /// <summary>A fixture capture's window, which is not one of the profile's windows.</summary>
    internal MainWindow? CaptureWindow { get; set; }

    public string? ErrorOf(string sessionId) => startErrors.GetValueOrDefault(sessionId);

    /// <summary>A capture's error tile: the error a start would end in.</summary>
    public void SetError(string sessionId, string? error)
    {
        if (error is null) startErrors.Remove(sessionId);
        else startErrors[sessionId] = error;
    }

    static string Documents => Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments);

    /// <summary>getDialogDefaults: each provider's workspace root, the recent folders that are there, the preferences.</summary>
    public (Dictionary<string, string> Roots, List<string> Recent) DialogDefaults() =>
        (NewSession.WorkspaceRoots(Documents),
         State.RecentFolders.Where(f => Fixture is not null || WslPaths.Parse(f, WslShare) is not null || Directory.Exists(f)).ToList());

    static string WslShare => Environment.GetEnvironmentVariable("REFRAME_WSL_SHARE") is { Length: > 0 } s ? s : @"\\wsl.localhost";

    void FollowSpawns(HostConnection connection)
    {
        instances = connection.Welcome.Sessions.Select(s => s.Instance).Append(instances).Max();
        connection.HostEvent += message => Ui.InvokeAsync(() => HostEventReceived(message));
    }

    /// <summary>spawned, spawn-failed and exit of the sessions this connection started (or found running).</summary>
    void HostEventReceived(JsonObject message)
    {
        var type = (string?)message["type"];
        if (type == "hook")
        {
            if (message["message"] is JsonObject asked && (string?)asked["event"] == "OpenThread")
            {
                if (asked["payload"] is JsonObject { } ready && ready.ContainsKey("toolsReady"))
                {
                    _ = ToolsReadyAsync((string?)asked["sessionId"]);
                    return;
                }
                _ = asked["payload"] is JsonObject { } body ? body.ContainsKey("wake") ? WakeThreadAsync(asked) : body.ContainsKey("read") ? ReadThreadAsync(asked) : body.ContainsKey("close") ? CloseThreadAsync(asked) : body.ContainsKey("move") ? MoveThreadAsync(asked) : body.ContainsKey("rename") ? RenameThreadAsync(asked) : body.ContainsKey("setGoal") ? SetGoalAsync(asked) : body.ContainsKey("setModel") ? SetThreadModelAsync(asked) : OpenThreadAsync(asked) : OpenThreadAsync(asked);
                return;
            }
            if (message["message"] is JsonObject sold && (string?)sold["event"] == "SalesPage")
            {
                SalesPageAsked(sold);
                return;
            }
            if (message["message"] is JsonObject handed && (string?)handed["event"] == "HandOff")
            {
                _ = HandOffAsync(handed);
                return;
            }
            if (message["message"] is JsonObject submitted && (string?)submitted["event"] == "UserPromptSubmit")
            {
                PromptSubmitted((string?)submitted["sessionId"], submitted["payload"]?["prompt"] is JsonValue text && text.TryGetValue<string>(out var prompt) ? prompt : null);
                return;
            }
            if (message["message"] is JsonObject stopped && (string?)stopped["event"] == "Stop")
            {
                GeminiStopped(stopped);
                return;
            }
            // The status line input of reframe's Claude Code sessions: its rate_limits are the Claude quota, and its
            // model and effort what the thread's tile header shows.
            if (message["message"] is JsonObject hook && (string?)hook["event"] == "StatusLine")
            {
                // The client can report its version even if it was started through a wrapper.
                if (Formats.ClaudeStatusLineNotice(hook["payload"]) is { } notice) System.Diagnostics.Trace.WriteLine(notice);
                if (Quotas.ApplyStatusLine(hook["payload"]?["rate_limits"], DateTimeOffset.Now.ToUnixTimeMilliseconds()))
                    QuotaChanged?.Invoke();
                if ((string?)hook["sessionId"] is { Length: > 0 } sessionId)
                    _ = ReadModelInUseAsync(sessionId, ModelBadge.FromStatusLine(hook["payload"]), (string?)hook["payload"]?["transcript_path"]);
            }
            return;
        }
        if ((string?)message["sessionId"] is not { } id || (int?)message["instance"] is not { } instance) return;
        if (!HostSessions.TryGetValue(id, out var hosted) || hosted.Instance != instance) return;
        switch (type)
        {
            case "spawned":
                endedAt.Remove(id);
                HostSessions[id] = hosted with { Pid = (int?)message["pid"] ?? 0 };
                if (State.Sessions.TryGetValue(id, out var record) && (int?)message["pid"] is { } pid)
                {
                    record.Pid = pid;
                    CheckClientFormat(pid, record.Launch.Provider == "gemini");
                }
                // Its tile header names the client it runs.
                HeaderChanged(id);
                Spawned(id, true);
                return;
            case "spawn-failed":
                Log($"session could not start: {id} the host could not start its process: {(string?)message["message"]}");
                startErrors[id] = "spawnFailed";
                break;
            case "exit":
                Exited(id);
                Spawned(id, false);
                return;
            default:
                return;
        }
        // The tile shows the card over the ended session (its terminal stays readable until then).
        HostSessions.Remove(id);
        LeaveOlderHost(id);
        HostStatus.Remove(id);
        Spawned(id, false);
        SessionChanged(id);
    }

    /// <summary>The session's process exited (or was ended here, its tile kept): the tile shows the card over it.</summary>
    void Exited(string id)
    {
        endedAt[id] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        ClientGone(id);
        // A new process starts with an empty prompt, and with its launch model and effort until it reports.
        if (InputGuard.UserWrote(id)) TakenOver(id, "the user wrote in its terminal");
        InputGuard.Forget(id);
        toldPages.Forget(id);
        modelsInUse.Remove(id);
        HostSessions.Remove(id);
        LeaveOlderHost(id);
        HostStatus.Remove(id);
        HeaderChanged(id);
        SessionChanged(id);
    }

    /// <summary>Every window showing the session builds its tile anew (a terminal or the card).</summary>
    /// <summary>The bell of the thread's row (<see cref="Notifications.Bell"/>).</summary>
    public bool? BellOf(string sessionId) =>
        State.Sessions.TryGetValue(sessionId, out var record) ? Notifications.Bell(State.Preferences, record) : null;

    /// <summary>The row's bell clicked: the thread's notifications muted or on, as the user's choice for it.</summary>
    public void ToggleMute(string sessionId)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record)) return;
        record.Notify = Notifications.Muted(State.Preferences, record);
        Save();
        SessionChanged(sessionId);
    }

    /// <summary>Whether the thread's row may be dragged under another thread's (null: to the top level).</summary>
    public bool CanMoveInSidebar(string sessionId, string? under) => SidebarDropOf(sessionId, under, out _);

    /// <summary>A thread's row dropped under another's or at the top level: that thread becomes its working parent (it
    /// gets its reports and manages it: goal, model, name, folder; none at the top level, where it is a manager and may run audits). Who opened it (and may delete it
    /// without asking) does not change.</summary>
    public void MoveInSidebar(string sessionId, string? under)
    {
        if (!SidebarDropOf(sessionId, under, out var store) || State.Sessions[sessionId].SidebarParent == store) return;
        // Its awaited reports follow: a working parent's wait names no thread, and is resolved when the report is due.
        State.Sessions[sessionId].SidebarParent = store;
        Save();
        ListChanged();
        WriteThreadMap();
    }

    bool SidebarDropOf(string sessionId, string? under, out string? store)
    {
        store = null;
        if (!State.Sessions.TryGetValue(sessionId, out var record)) return false;
        SessionRecord? target = null;
        if (under is not null && !State.Sessions.TryGetValue(under, out target)) return false;
        return SidebarDrop.TryDrop(record, target, State.Sessions, out store);
    }

    /// <summary>A thread was renamed: its tile's label, the list, the tray and threads.json show it now; the tile itself
    /// (its terminal, a chat view's unsent text) stays as it is.</summary>
    void NameChanged(string sessionId)
    {
        foreach (var window in windows.Values) window.NameChanged(sessionId);
        CaptureWindow?.NameChanged(sessionId);
        ListChanged();
        RefreshTray();
        WriteThreadMap();
    }

    void SessionChanged(string sessionId)
    {
        foreach (var window in windows.Values) window.SessionChanged(sessionId);
        CaptureWindow?.SessionChanged(sessionId);
        ListChanged();
        RefreshTray();
    }

    /// <summary>A first prompt goes through a file, whatever its length, and Claude Code's command line carries only the line
    /// pointing at it. Microsoft Defender reads command lines: a security brief on one ("SplunkVoyager-PS-Analyzer",
    /// 2026-12-14) was taken for a ClickFix trojan and the process killed at every start. Once: the record keeps the pointer.
    /// A Gemini thread's prompt is typed in, not passed. Whether it changed.</summary>
    bool FirstPromptThroughFile(SessionRecord record)
    {
        if (record.Launch.Provider == "gemini" || record.Used == true
            || record.Launch.InitialPrompt is not { Length: > 0 } prompt || LongMessages.IsPointer(prompt)) return false;
        record.Launch.InitialPrompt = ThroughFile(record, prompt, out _, inlineLimit: 0);
        return record.Launch.InitialPrompt != prompt;
    }

    /// <summary>createSession: checks the folder (offering to create it) and claude, then the session is added to
    /// the window and started. The error the dialog shows (and the WSL distribution without claude), or null.</summary>
    /// <param name="sessionId">The new thread's id, when the caller has to know it beforehand.</param>
    /// <param name="commit">Asked once its plan and its files are there, with no wait between its answer and the start of the thread: false makes
    /// nothing, and nothing of it stays ("notWanted").</param>
    /// <returns><see cref="NotStartedError"/>: the thread is there and was not started.</returns>
    public async Task<(string? Error, string? Distro)> CreateSessionAsync(string windowId, NewSessionRequest request, Func<string, bool> offerToCreate, bool quiet = false,
        Func<bool>? commit = null, string? sessionId = null)
    {
        var cwd = request.Cwd.Trim();
        var wsl = WslPaths.Parse(cwd, WslShare);
        if (!FolderThere(cwd) && (Fixture is not null || !Path.IsPathFullyQualified(cwd) || !offerToCreate(cwd) || !CreateFolder(cwd)))
            return ("folderMissing", null);
        if (Fixture is not null || !Writable) return (null, null);
        var record = NewSession.CreateRecord(request, State.Preferences, sessionId ?? Guid.NewGuid().ToString(), Guid.NewGuid().ToString(), Now());
        FirstPromptThroughFile(record);
        // What was written for it so far goes again when it is not made after all.
        List<string?> own = [Path.Combine(MessagesDir, record.Id)];
        SpawnPlans.Plan plan;
        IReadOnlyList<string>? written = null;
        var made = false;
        try
        {
            try
            {
                plan = await PlanAsync(record, "new", null);
            }
            catch (Exception e) when (e is HostServiceException or FormatException or IOException)
            {
                SetStatus(Status + $" (new session: {e.Message})");
                return ("claudeNotFound", wsl?.Distro);
            }
            if (!plan.Ok) return (plan.Error is "folderMissing" or "agyNotFound" ? plan.Error : "claudeNotFound", plan.Error == "claudeNotFound" ? wsl?.Distro : null);
            if (commit is not null)
            {
                own.AddRange([plan.SettingsFile, .. plan.Files.Select(f => f.File)]);
                written = await SpawnFiles.WriteAsync(plan);
                if (!commit()) return ("notWanted", null);
            }
            made = true;
        }
        finally
        {
            if (!made) ChildHandoff.Discard(record.Id, own);
        }
        NewSession.Remember(State, record);
        // A thread another thread or a task opens is placed without taking the selection or the focus from the user.
        if (windows.TryGetValue(windowId, out var window))
        {
            if (quiet) window.PlaceSessionQuietly(record.Id);
            else window.PlaceSession(record.Id, null);
        }
        else Save();
        return (await SpawnAsync(record, plan, "new", written) ? null : NotStartedError, null);
    }

    /// <summary>A thread another session asked for (its <c>open_thread</c> tool): created as New session creates one,
    /// placed in the window that shows the session that asked (else the first), and started with its prompt.</summary>
    async Task OpenThreadAsync(JsonObject hook)
    {
        var openerId = (string?)hook["sessionId"];
        if (openerId is null || !State.Sessions.TryGetValue(openerId, out var opener)
            || NewSession.OpenedBy(hook["payload"], opener, State.Preferences) is not { } request)
        {
            System.Diagnostics.Trace.WriteLine($"threads: an open_thread request of {openerId} is not one reframe can open");
            DeliveryWithdrawn(hook);
            return;
        }
        // A model the subscription does not offer is not opened: agy would run its default instead, silently. The thread
        // tools refuse it first when they can read models.json; this covers the threads whose tools cannot (WSL).
        var asked = hook["payload"]?["model"] is JsonValue m && m.TryGetValue<string>(out var model) ? model : null;
        if (ModelCatalog.Refusal(ModelCatalog.Current, request.Provider, asked) is { } refusal)
        {
            System.Diagnostics.Trace.WriteLine($"threads: \"{request.Name}\" for {openerId} not opened: {refusal}");
            DeliveryWithdrawn(hook);
            if (Runs(openerId)) await TypeIntoAsync(openerId, $"[Reframe: open_thread: \"{request.Name}\" was not opened: {refusal}]");
            return;
        }
        // No runaway delegation: threads opening threads stop a few levels down, and one thread runs a handful at a time.
        if (ThreadLimits.Refusal(openerId, State.Sessions, Runs) is { } limit)
        {
            System.Diagnostics.Trace.WriteLine($"threads: \"{request.Name}\" for {openerId} not opened: {limit}");
            DeliveryWithdrawn(hook);
            if (Runs(openerId)) await TypeIntoAsync(openerId, $"[Reframe: open_thread: \"{request.Name}\" was not opened: {limit}.]");
            return;
        }
        if (request.Role != "worker")
        {
            await OpenThreadAsync(hook, opener, request);
            return;
        }
        // Workers are counted here, where they are opened: the tool's own count misses the ones not listed yet.
        if (ThreadLimits.WorkerRefusal(openerId, State.Sessions, Works,
                [.. startingWorkers.Where(s => s.Value == openerId).Select(s => s.Key)]) is { } full)
        {
            System.Diagnostics.Trace.WriteLine($"threads: worker \"{request.Name}\" for {openerId} not opened: {full}");
            DeliveryWithdrawn(hook);
            if (Runs(openerId)) await TypeIntoAsync(openerId, $"[Reframe: request_worker: \"{request.Name}\" was not opened: {full}.]");
            return;
        }
        var workerId = Guid.NewGuid().ToString();
        startingWorkers[workerId] = openerId;
        try
        {
            await OpenThreadAsync(hook, opener, request, workerId);
        }
        finally
        {
            startingWorkers.Remove(workerId);
        }
    }

    /// <summary>The workers being opened (id, opener): they count as working before their records are there.</summary>
    readonly Dictionary<string, string> startingWorkers = new(StringComparer.Ordinal);

    /// <summary>It runs and has work: not stopped, or what it was given has not reached it yet.</summary>
    bool Works(SessionRecord record) => Runs(record.Id)
        && (!Stopped(StatusOf(record.Id)) || InStartingTurn(record.Id) || record.ReportWaits?.Any(w => w.To is null && w.Started != true) == true);

    async Task OpenThreadAsync(JsonObject hook, SessionRecord opener, NewSessionRequest request, string? sessionId = null)
    {
        var openerId = opener.Id;
        var id = sessionId ?? Guid.NewGuid().ToString();
        TaskCompletionSource<bool>? wait = null;
        // Its delivery stands once the thread is made, whether its start is confirmed or not.
        var settled = false;
        void SettleDelivery()
        {
            if (settled) return;
            settled = true;
            if (wait is null) DeliveryWithdrawn(hook);
            else DeliveryTaken(hook);
        }
        // The prompt is only here until its thread is there: a stop of Reframe before that is told to who asked for it (#1018).
        var lost = Direct(openerId, ThreadLimits.NotOpened(request.Role == "worker", request.Name, "Reframe stopped before it was started. Ask for it again if it is still needed"));
        try
        {
            var error = await OpenThreadAsync(hook, opener, request, id, () =>
            {
                if (Quitting) return false;
                EndDirect(lost, Typed.Yes);
                wait = AwaitSpawn(id);
                // A quit waits a little for its start.
                writesBeforeEnter++;
                return true;
            });
            SettleDelivery();
            if (wait is { } started) _ = TellIfNotStartedAsync(openerId, request, id, started, sent: error != NotStartedError);
            // Nothing is there that could tell it.
            else if (!Quitting && State.Sessions.ContainsKey(openerId)) await TypeIntoAsync(openerId, ThreadLimits.NotOpened(request.Role == "worker", request.Name, error switch
            {
                "folderMissing" => "its folder is not there",
                "claudeNotFound" => "Claude Code was not found, or did not say how to start it",
                "agyNotFound" => "Gemini's client was not found",
                _ => error ?? "unknown",
            }));
        }
        finally
        {
            SettleDelivery();
            if (wait is not null) WriteEntered();
            if (!Quitting) EndDirect(lost, Typed.Yes);
        }
    }

    /// <param name="commit">Asked right before the thread is made and started: false, and it is not.</param>
    /// <returns>As <see cref="CreateSessionAsync"/>.</returns>
    async Task<string?> OpenThreadAsync(JsonObject hook, SessionRecord opener, NewSessionRequest request, string sessionId, Func<bool> commit)
    {
        var openerId = opener.Id;
        var window = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, openerId)) ?? State.Windows.FirstOrDefault();
        if (window is null) return "no window";
        // Another folder only when the new thread's client already trusts it (a thread of that client works or worked
        // there, or the user trusted it in Claude Code): anywhere else it would wait at the trust prompt. Else the opener's.
        if (!ThreadFolders.SameFolder(request.Cwd, opener.Cwd))
        {
            string? claudeJson = null;
            try
            {
                claudeJson = File.ReadAllText(ThreadFolders.ClaudeJsonPath(ClaudeRegistry.Home()));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
            if (!ThreadFolders.Trusted(request.Provider, request.Cwd, State.Sessions.Values, claudeJson))
            {
                System.Diagnostics.Trace.WriteLine($"threads: \"{request.Name}\" for {openerId}: {request.Cwd} is not trusted; opened in the opener's folder");
                if (Runs(openerId)) await TypeIntoAsync(openerId, $"[Reframe: open_thread: {request.Cwd} is not a folder {(request.Provider == "gemini" ? "agy" : "Claude Code")} trusts yet (no thread of it has worked there), so \"{request.Name}\" opens in your folder; give it the paths in its prompt.]");
                request = request with { Cwd = opener.Cwd };
            }
        }
        try
        {
            var (error, _) = await CreateSessionAsync(window.Id, request, _ => false, quiet: true, commit: commit, sessionId: sessionId);
            System.Diagnostics.Trace.WriteLine(error is null
                ? $"threads: opened \"{request.Name}\" ({request.Provider}) for {openerId}"
                : $"threads: \"{request.Name}\" for {openerId} could not open: {error}");
            if (error is null && request.Name is { Length: > 0 } watched)
            {
                if (State.Sessions.Values.LastOrDefault(r => r.OpenedBy == openerId && r.Name == watched) is { } opened)
                {
                    AwaitReport(opened.Id, null);
                    // Its goal: given with /goal once its Claude Code takes input (SyncGoals), or by Reframe at each stop (Gemini).
                    if (ThreadGoals.Normalize(hook["payload"]?["goal"] is JsonValue g && g.TryGetValue<string>(out var goalText) ? goalText : null) is { } wanted) SetGoalOf(opened, wanted);
                }
                _ = WatchOpenedThreadAsync(openerId, watched);
            }
            if (error is null) _ = WarnRepoOverlapAsync(openerId, request.Name ?? "", request.InitialPrompt ?? "", request.Cwd);
            return error;
        }
        catch (Exception e)
        {
            System.Diagnostics.Trace.WriteLine($"threads: \"{request.Name}\" for {openerId} failed: {e.Message}");
            return e.Message;
        }
    }

    /// <summary>Tells the opener when the new thread's prompt names a working tree another busy thread is editing (its
    /// transcript's latest Edit and Write calls): advice only, the thread is open either way.</summary>
    async Task WarnRepoOverlapAsync(string openerId, string name, string prompt, string cwd)
    {
        var busy = State.Sessions.Values
            .Where(r => r.Id != openerId && r.Name != name && r.Launch.Provider != "gemini" && Runs(r.Id) && StatusOf(r.Id) is "busy" or "background")
            .Select(r => (Name: r.Name ?? r.Id, r.ClaudeSessionId)).ToList();
        if (busy.Count == 0) return;
        var overlaps = await System.Threading.Tasks.Task.Run(() => RepoOverlap.Overlaps(prompt + "\n" + cwd,
            busy.Select(b => (b.Name, (IEnumerable<string>)RepoOverlap.EditedFiles(RepoOverlap.TailLines(FindTranscript(b.ClaudeSessionId))).ToList()))));
        if (overlaps.Count == 0) return;
        System.Diagnostics.Trace.WriteLine($"threads: \"{name}\" shares a working tree with busy {string.Join(", ", overlaps.Select(o => o.Thread).Distinct())}; telling {openerId}");
        if (Runs(openerId)) await TypeIntoAsync(openerId, RepoOverlap.Advice(name, overlaps));
    }

    static bool FolderThere(string cwd) => cwd != "" && Directory.Exists(cwd);

    static bool CreateFolder(string folder)
    {
        try
        {
            Directory.CreateDirectory(folder);
            return Directory.Exists(folder);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
        {
            Log($"could not create session folder {folder}: {e.Message}");
            return false;
        }
    }

    /// <summary>restartSession: Resume (or Take over) and Start fresh on the tile's card.</summary>
    public void RestartSession(string windowId, string sessionId, bool fresh)
    {
        if (!Writable || !State.Sessions.TryGetValue(sessionId, out var record) || HistoryBusy.Contains(record.ClaudeSessionId) || Runs(sessionId)) return;
        NewSession.Restart(record, fresh, Guid.NewGuid().ToString(), Now());
        // A new conversation has no /goal yet: it is given the goal again.
        if (fresh) record.GoalSent = null;
        Saved();
        _ = StartOrTakeOverAsync(sessionId, fresh ? "new" : "resume", windowId);
    }

    /// <summary>openSession for one of reframe's sessions that does not run: open again and resumed.</summary>
    public void Resume(string windowId, string sessionId)
    {
        if (!Writable || !State.Sessions.TryGetValue(sessionId, out var record) || Runs(sessionId)) return;
        record.Lifecycle = "open";
        _ = StartOrTakeOverAsync(sessionId, "resume", windowId);
    }

    /// <summary>startOrTakeOver: starts the session, unless its conversation runs in another terminal; then it is
    /// taken over after asking in the window (no answer: its tile says so and offers Take over).</summary>
    async Task StartOrTakeOverAsync(string sessionId, string mode, string? windowId)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record) || HistoryBusy.Contains(record.ClaudeSessionId)) return;
        if (State.HiddenThreads.Any(h => h.ClaudeSessionId == record.ClaudeSessionId)) return;
        if (!startsPending.Add(sessionId)) return;
        try
        {
            startErrors.Remove(sessionId);
            await WaitForImages(record.ClaudeSessionId);
            // A capture starts nothing: the error a start would end in is what it shows.
            if (Fixture is not null)
            {
                if (!FolderThere(record.Cwd)) startErrors[sessionId] = "folderMissing";
                SessionChanged(sessionId);
                return;
            }
            if (Connection is not { IsOpen: true } || Services?.Offers("launch") != true || Connection.Welcome.Hooks is null)
            {
                startErrors[sessionId] = "hostCrashed";
                SessionChanged(sessionId);
                return;
            }
            Elsewhere? outside = null;
            try
            {
                if (mode == "resume") outside = await RunningElsewhereAsync(record);
            }
            catch (Exception e) when (e is HostServiceException or IOException or UnauthorizedAccessException)
            {
                Log($"could not tell whether a session runs elsewhere, starting it: {e.Message}");
            }
            if (outside is { } found)
            {
                var asked = windowId is not null && windows.TryGetValue(windowId, out var window) && window.ConfirmTakeover(Label(record));
                Log($"session runs elsewhere already: {sessionId} pid {found.Entry.Pid} asked {asked}");
                // How it runs there, read before it is ended: it goes on here with that provider and those options.
                var there = asked && found.Distro is null ? LaunchOfOutside(found.Entry.Pid) : null;
                if (!asked || !await StopOutsideAsync(found))
                {
                    if (asked) MessageBox.Show(windows[windowId!], Strings.T("takeover.failed"), "Reframe", MessageBoxButton.OK, MessageBoxImage.Error);
                    startErrors[sessionId] = "runningElsewhere";
                    SessionChanged(sessionId);
                    return;
                }
                // Resumed in another folder, the conversation went on there; so it does here. It was used there, too.
                if (found.Entry.Cwd is { Length: > 0 } cwd) record.Cwd = found.WindowsPath(cwd);
                Takeover.Resumed(record.Launch, there);
                if (await WithTimeout(Task.Run(() => ClaudeRegistry.TranscriptModifiedAt(found.Home, record.ClaudeSessionId)), null) is { } usedThere
                    && usedThere > record.LastActiveAt)
                    record.LastActiveAt = usedThere;
                Save();
            }
            // Its tile was closed meanwhile, or it started. (The host's own session, not Runs: a thread moving to a new
            // client counts as running while this very start brings it back.)
            if (!State.Windows.Any(w => LayoutActions.WindowHasSession(w, sessionId)) || HostSessions.ContainsKey(sessionId) && RunStatus(sessionId) != "ended") return;
            if (FirstPromptThroughFile(record)) Save();
            var plan = await PlanAsync(record, mode, null);
            if (!plan.Ok)
            {
                startErrors[sessionId] = plan.Error ?? "spawnFailed";
                Log($"session could not start: {sessionId} {plan.Error} {string.Join("; ", plan.Warnings)}");
                SessionChanged(sessionId);
                return;
            }
            await SpawnAsync(record, plan, mode);
        }
        catch (Exception e) when (e is HostServiceException or FormatException or IOException or UnauthorizedAccessException)
        {
            Log($"session could not start: {sessionId} {e.Message}");
            startErrors[sessionId] = "spawnFailed";
            SessionChanged(sessionId);
        }
        finally
        {
            startsPending.Remove(sessionId);
        }
    }

    /// <summary>Conversations being adopted from the list, so two clicks make one record (adopting).</summary>
    readonly HashSet<string> adopting = [];

    /// <summary>recordFor: the session to open for a list entry that is no session of reframe's yet: the one that
    /// already has its conversation, else a new record for a past chat (found) or for a claude running in another
    /// terminal, ended there first after asking (adopt). Null when there is nothing (any more) to open.</summary>
    public async Task<string?> RecordForAsync(string windowId, ListItemRef item)
    {
        if (Fixture is not null || !Writable || item.ClaudeSessionId is not { } claudeId) return null;
        // A hidden thread is never opened, adopted, resumed or taken over.
        if (HistoryBusy.Contains(claudeId) || State.HiddenThreads.Any(h => h.ClaudeSessionId == claudeId)) return null;
        string? Known() => State.Sessions.Values.FirstOrDefault(r => r.ClaudeSessionId == claudeId)?.Id;
        if (Known() is { } known) return known;
        if (!adopting.Add(claudeId)) return null;
        try
        {
            var record = item.Kind switch
            {
                ListItemKind.Found => await FoundRecordAsync(item, claudeId),
                ListItemKind.Running => await TakeOverRunningAsync(windowId, item, claudeId),
                _ => null,
            };
            if (record is null) return null;
            if (Known() is { } meanwhile) return meanwhile;
            State.Sessions[record.Id] = record;
            Log($"session adopted from the list: {record.Id} ({item.Kind})");
            return record.Id;
        }
        catch (Exception e) when (e is HostServiceException or IOException or UnauthorizedAccessException)
        {
            Log($"could not open the list entry {claudeId}: {e.Message}");
            return null;
        }
        finally
        {
            adopting.Remove(claudeId);
        }
    }

    /// <summary>A past chat's record, in the folder its transcript tells (in WSL: under the share).</summary>
    async Task<SessionRecord?> FoundRecordAsync(ListItemRef item, string claudeId)
    {
        if (Connection is not { } connection) return null;
        TranscriptItem? info;
        Func<string, string> windowsPath = folder => folder;
        if (string.IsNullOrEmpty(item.Distro)) info = await new HostTranscriptSource(connection, ClaudeRegistry.Home()).FindAsync(claudeId);
        else if (wslScan?.Sources.FirstOrDefault(s => string.Equals(s.Distro, item.Distro, StringComparison.OrdinalIgnoreCase)) is { } source)
        {
            info = await WithTimeout(source.Transcripts.FindAsync(claudeId), null);
            windowsPath = source.WindowsPath;
        }
        else return null;
        if (string.IsNullOrEmpty(info?.Cwd))
        {
            Log($"found session has no folder: {claudeId}");
            return null;
        }
        // Its provider, from the model its transcript last used (Windows chats; reframe's default otherwise).
        var model = string.IsNullOrEmpty(item.Distro) ? await Task.Run(() => ClaudeRegistry.LastModel(ClaudeRegistry.Home(), claudeId)) : null;
        var provider = Takeover.ProviderOfModel(model);
        Log($"found session's provider from its transcript: {claudeId} {provider ?? "unknown"}");
        return Takeover.Adopted(claudeId, windowsPath(info.Cwd), null, info.ModifiedAt > 0 ? info.ModifiedAt : null, Now(),
            provider is null ? null : new LaunchOptions { Provider = provider });
    }

    /// <summary>A claude running in another terminal (Windows): asked first, ended there, then adopted; a name the user
    /// gave it survives.</summary>
    async Task<SessionRecord?> TakeOverRunningAsync(string windowId, ListItemRef item, string claudeId)
    {
        if (!string.IsNullOrEmpty(item.Distro) || !windows.TryGetValue(windowId, out var window)) return null;
        var home = ClaudeRegistry.Home();
        var entry = await Task.Run(() => ClaudeRegistry.Entry(home, item.Pid));
        if (entry is not { Cwd: { Length: > 0 } cwd } || entry.SessionId != claudeId || !ClaudeRegistry.Alive(entry.Pid))
        {
            Log($"running session is gone, nothing to take over: pid {item.Pid}");
            return null;
        }
        if (!window.ConfirmTakeover(entry.Name ?? Path.GetFileName(cwd.TrimEnd('\\', '/')))) return null;
        Log($"taking over session from another terminal: pid {item.Pid}");
        var launch = LaunchOfOutside(entry.Pid);
        if (!await StopOutsideAsync(new Elsewhere(entry, null, home)))
        {
            MessageBox.Show(window, Strings.T("takeover.failed"), "Reframe", MessageBoxButton.OK, MessageBoxImage.Error);
            return null;
        }
        var modified = await Task.Run(() => ClaudeRegistry.TranscriptModifiedAt(home, claudeId));
        return Takeover.Adopted(claudeId, cwd, entry.NameSource == "user" ? entry.Name : null, modified, Now(), launch);
    }

    static string Label(SessionRecord record) => StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);

    Takeover? takeoverStopper() => takeover ??= Store is { ReadOnly: false }
        ? new Takeover(consoles, ClaudeRegistry.Alive, KillTreeAsync, ms => Task.Delay(ms), Log)
        : null;

    /// <summary>A claude running a session's conversation outside reframe: its registry entry, the WSL distribution it
    /// runs in (null: Windows) and Claude Code's home there, as Windows reaches it.</summary>
    sealed record Elsewhere(RunningClaude Entry, string? Distro, string Home)
    {
        public string WindowsPath(string folder) => Distro is null ? folder : WslSource.WindowsPath(Distro, folder, WslShare);
    }

    /// <summary>How long a WSL distribution's files over the share may take to answer (SHARE_TIMEOUT_MS).</summary>
    static readonly TimeSpan ShareTimeout = TimeSpan.FromSeconds(3);

    static async Task<T> WithTimeout<T>(Task<T> task, T fallback) =>
        await Task.WhenAny(task, Task.Delay(ShareTimeout)) == task ? await task : fallback;

    /// <summary>runningElsewhere: the claude running the session's conversation outside reframe (not one of the host's
    /// own, nor the session's own last process), if any; in WSL only if its distribution runs (asking one that does not
    /// would start it), its registry read over the share and its process asked of the distribution.</summary>
    async Task<Elsewhere?> RunningElsewhereAsync(SessionRecord record)
    {
        if (WslPaths.Parse(record.Cwd, WslShare) is not { } where)
        {
            var own = HostSessions.Values.Select(s => s.Pid).Append((int)(record.Pid ?? 0)).ToHashSet();
            var home = ClaudeRegistry.Home();
            return await Task.Run(() => ClaudeRegistry.Running(home).FirstOrDefault(e => e.SessionId == record.ClaudeSessionId && !own.Contains(e.Pid)))
                is { } entry ? new Elsewhere(entry, null, home) : null;
        }
        if (await WslHomeAsync(where.Distro) is not { } wslHome || Services is not { } services) return null;
        var last = (int)(record.LinuxPid ?? 0);
        var entries = await WithTimeout(Task.Run(() => ClaudeRegistry.Entries(wslHome)), new List<RunningClaude>());
        foreach (var entry in entries.Where(e => e.SessionId == record.ClaudeSessionId && e.Pid != last))
            if (await WithTimeout(services.WslIsClaudeAsync(where.Distro, entry.Pid), false)) return new Elsewhere(entry, where.Distro, wslHome);
        return null;
    }

    /// <summary>Claude Code's home in a WSL distribution, as Windows reaches it; null when it has none or does not run
    /// (asking one that does not would start it).</summary>
    async Task<string?> WslHomeAsync(string distro)
    {
        if (Services is not { } services || !services.Offers("wsl")) return null;
        var running = await services.WslRunningAsync();
        if (!running.Any(d => string.Equals(d, distro, StringComparison.OrdinalIgnoreCase))) return null;
        return await services.WslInfoAsync(distro) is { Claude: not null, ClaudeHome: { } home } ? WslSource.WindowsPath(distro, home, WslShare) : null;
    }

    /// <summary>stopOutside: ends the claude the way its user would (in WSL as a signal, as from Ctrl+C); whether it went.</summary>
    async Task<bool> StopOutsideAsync(Elsewhere outside)
    {
        var result = outside.Distro is { } distro
            ? Services is { } services ? await services.WslStopClaudeAsync(distro, outside.Entry.Pid) : "failed"
            : takeoverStopper() is { } stopper ? await stopper.StopExternalClaudeAsync(outside.Entry.Pid) : "failed";
        Log($"other terminal stopped: {outside.Entry.Pid} {result}");
        return result != "failed";
    }

    /// <summary>The host's spawn plan for the session (in WSL folders with the distribution's claude).</summary>
    async Task<SpawnPlans.Plan> PlanAsync(SessionRecord record, string mode, string? freshClaudeSessionId)
    {
        if (Connection is not { IsOpen: true } connection || Services is not { } services || connection.Welcome.Hooks is not { } hooks)
            throw new HostServiceException("unavailable", "no pty host attached");
        var env = new Dictionary<string, string>();
        foreach (System.Collections.DictionaryEntry e in Environment.GetEnvironmentVariables())
            if (e.Key is string key && e.Value is string value) env[key] = value;
        JsonObject? wsl = null;
        if (WslPaths.Parse(record.Cwd, WslShare) is { } where && services.Offers("wsl"))
        {
            var info = await connection.CallAsync("wsl", "info", new JsonObject { ["distro"] = where.Distro });
            var wslExe = env.GetValueOrDefault("REFRAME_WSL_EXE");
            var node = env.GetValueOrDefault("REFRAME_NODE");
            var command = wslExe is { Length: > 0 } && System.Text.RegularExpressions.Regex.IsMatch(wslExe, @"\.(c|m)?js$", System.Text.RegularExpressions.RegexOptions.IgnoreCase) && node is { Length: > 0 }
                ? new JsonObject { ["file"] = node, ["prefixArgs"] = new JsonArray(wslExe), ["env"] = new JsonObject() }
                : new JsonObject
                {
                    ["file"] = wslExe is { Length: > 0 } ? wslExe : Path.Combine(env.GetValueOrDefault("SystemRoot") ?? @"C:\Windows", "System32", "wsl.exe"),
                    ["prefixArgs"] = new JsonArray(), ["env"] = new JsonObject(),
                };
            wsl = new JsonObject
            {
                ["share"] = WslShare, ["command"] = command,
                ["info"] = info is JsonObject o && (string?)o["claude"] is { Length: > 0 } ? o.DeepClone() : null,
                ["homeDir"] = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
            };
        }
        var claudeHome = ClaudeRegistry.Home();
        // An Anthropic session's status line is captured for the quota: a host that relays it to the user's own
        // status line always, an older one only when the user has none of their own.
        var capture = false;
        if (record.Launch.Provider == "anthropic" && services.Offers("quota") && string.IsNullOrEmpty(env.GetValueOrDefault("REFRAME_E2E")))
        {
            try
            {
                capture = services.RelaysStatusLine
                    || (bool?)await connection.CallAsync("quota", "statusLine", new JsonObject { ["claudeHome"] = claudeHome }) == false;
            }
            catch (HostServiceException) { }
        }
        // A session renamed here starts with its new name (the spawn plan passes claudeName as --name).
        if (ShellActions.NameToSync(record) is { } renamed)
        {
            ShellActions.NameSynced(record, renamed);
            SaveSoon();
        }
        var input = SpawnPlans.Input(record, mode, freshClaudeSessionId, env, claudeHome, Path.Combine(App.ProfileDir, "hooks"), hooks,
            State.Preferences.ClaudeBin, env.GetValueOrDefault("REFRAME_CLIENT_ADOPTION"), capture, wsl,
            record.Launch.Provider == "anthropic" ? State.Preferences.BrowserAnthropic : State.Preferences.BrowserChatgpt,
            record.Launch.Provider is "anthropic" or "gemini" ? NewSession.DefaultsFor(State.Preferences, record.Launch.Provider).Model : null);
        // The thread tools' scheduled tasks (a host without them ignores it).
        if (wsl is null) input["tasksDir"] = TasksDir;
        input["taskList"] = State.Preferences.TaskList;
        var plan = SpawnPlans.Parse(await connection.CallAsync("launch", "spawnPlan", input));
        foreach (var warning in plan.Warnings) Log($"spawn plan: {record.Id}: {warning}");
        return plan;
    }

    /// <summary>Writes the plan's files and sends the spawn; the session runs (starting) from now on. False when that did not reach the host: its tile
    /// says so.</summary>
    /// <param name="written">What the log should say of its files, when they were written already: then nothing waits before the spawn.</param>
    async Task<bool> SpawnAsync(SessionRecord record, SpawnPlans.Plan plan, string requested, IReadOnlyList<string>? written = null)
    {
        if (Connection is not { IsOpen: true } connection)
        {
            StartNotSent(record);
            return false;
        }
        // A new thread's first hook reads its role from threads.json: it is listed there before it starts.
        WriteThreadMap();
        foreach (var note in written ?? await SpawnFiles.WriteAsync(plan)) Log($"session start: {record.Id} {note}");
        var instance = ++instances;
        toldPages.Forget(record.Id);
        startErrors.Remove(record.Id);
        LeaveOlderHost(record.Id);
        HostSessions[record.Id] = new HostSession(record.Id, instance, 0, null, (string?)plan.Meta["claudeHome"], record.ClaudeSessionId);
        HostStatus.Remove(record.Id);
        Synthetic.Remove(record.Id);
        Log($"session start: {record.Id} {plan.Mode} in {plan.Cwd}");
        idleClock.Used(record.Id, DateTimeOffset.Now);
        if (record.IdleEndedAt is not null)
        {
            record.IdleEndedAt = null;
            Save();
        }
        if (!await connection.SpawnAsync(SpawnPlans.Spawn(record.Id, instance, plan, State.Preferences.Terminal)))
        {
            StartNotSent(record);
            return false;
        }
        AwaitToolsForFirstPrompt(record, requested);
        SessionChanged(record.Id);
        return true;
    }
}
