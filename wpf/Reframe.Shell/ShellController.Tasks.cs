using System.Diagnostics;
using System.IO;
using System.Text.Json.Nodes;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Scheduled tasks (ScheduledTasks): the threads save them through their thread tools into the profile's
/// <c>tasks</c> folder; here they are watched, and each one due is run: its prompt typed into its thread once the
/// thread is idle (an ended thread is resumed first, a busy one waited for), or a new thread started with it. A run
/// missed while reframe was closed runs once at the next start. With Settings' "Wake Reframe for scheduled tasks",
/// quitting leaves a Task Scheduler task that starts reframe in the tray when the next one is due.
/// </summary>
sealed partial class ShellController
{
    /// <summary>A run taken and not delivered yet.</summary>
    sealed class PendingRun(ScheduledTask task, DateTimeOffset since)
    {
        public ScheduledTask Task { get; } = task;
        public DateTimeOffset Since { get; } = since;
        /// <summary>Its place in its thread's queue: when it was sent (a held message keeps its first time across a
        /// restart), the oldest going in first.</summary>
        public DateTimeOffset Order { get; init; } = since;
        /// <summary>Since when it waits for its thread to take it (TaskWaitLimit): time paused does not count.</summary>
        public DateTimeOffset WaitingSince { get; set; } = since;
        /// <summary>A scheduled run: the task's runs before it was taken, written back if the shell stops before it is
        /// given (then it is due again at the next start).</summary>
        public TaskRuns? Before { get; init; }
        public DateTimeOffset? ResumedAt { get; set; }
        public bool Busy { get; set; }
        /// <summary>For a wake-up: the thread that sent it, told when it could not be delivered.</summary>
        public string? AskerId { get; init; }
        /// <summary>The text to type instead of the task's prompt: a wake-up from another thread (message_thread), which
        /// is not a saved task (nothing of it is written, only a failure is told).</summary>
        public string? Wake { get; init; }
        /// <summary>A message_thread message without wake: held again instead of resuming its thread, should the thread
        /// end before it is typed in.</summary>
        public HeldMessage? HoldIfEnded { get; init; }
        /// <summary>A watch's wake: the new item lines it brings (more merge in while it waits), typed in as
        /// <see cref="Watches.WakeText"/>. A watch's run is a saved task's run (unlike <see cref="Wake"/>).</summary>
        public List<string>? WatchItems { get; set; }
        /// <summary>The log told it waits for the user's unsent prompt.</summary>
        public bool WaitedForUser { get; set; }
        /// <summary>The top bar's Continue: its thread stays paused until it is typed in (the rest of the queue follows it).</summary>
        public bool Continues { get; set; }
        /// <summary>A Continue dropped (a new Pause, the user's prompt) while it was being given: not written, and if
        /// written already, it does not unmark the thread.</summary>
        public bool Superseded { get; set; }
        /// <summary>In a batch waiting for its turn to type (not written yet: kept if the shell stops meanwhile).</summary>
        public bool Typing { get; set; }
        /// <summary>Its batch is being written into the thread: if the shell stops now, whether it went in is unknown and it
        /// is not given again.</summary>
        public bool Writing { get; set; }
        /// <summary>The thread status the log last said it waits for (told once per status).</summary>
        public string? WaitedFor { get; set; }
    }

    static readonly TimeSpan TaskWaitLimit = TimeSpan.FromHours(12);
    /// <summary>Characters typed in at most when several waiting messages go into a thread together.</summary>
    const int BatchedMessagesLimit = 8000;
    static readonly TimeSpan ResumeLimit = TimeSpan.FromMinutes(3);

    List<ScheduledTask> tasks = [];
    readonly Dictionary<string, PendingRun> pendingRuns = [];
    DateTimeOffset prunedHooksAt;
    DispatcherTimer? taskTimer;
    DispatcherTimer? taskReload;
    FileSystemWatcher? taskWatcher;

    public static string TasksDir => Path.Combine(App.ProfileDir, "tasks");
    static string HeldFile => Path.Combine(MessagesDir, "held.json");
    /// <summary>Messages for ended threads (HeldMessages), loaded at the first use; the shell alone writes the file.</summary>
    List<HeldMessage>? held;
    List<HeldMessage> Held => held ??= HeldMessages.Load(HeldFile);
    public IReadOnlyList<ScheduledTask> ScheduledTasksList => tasks;
    public bool IsRunPending(string taskId) => pendingRuns.ContainsKey(taskId);

    /// <summary>A task's run that was typed into a thread, until the thread is idle again (seen busy since), or for two
    /// minutes when it never showed busy.</summary>
    sealed class TaskActivity(DateTimeOffset at, bool wake = false)
    {
        public DateTimeOffset At { get; } = at;
        public bool SeenBusy { get; set; }
        /// <summary>A wake-up that resumed the thread, not a task: no clock, only the end after it.</summary>
        public bool Wake { get; } = wake;
    }

    /// <summary>Threads whose run (a task's, or a wake-up that resumed them) ended with the thread idle: when that run
    /// started, and since when the thread has been idle. "End threads after their scheduled run" ends them.</summary>
    readonly Dictionary<string, (DateTimeOffset RunAt, DateTimeOffset IdleSince)> endAfterRun = [];
    /// <summary>When the user last sent a message from the chat view (its keys do not go through the terminal).</summary>
    readonly Dictionary<string, DateTimeOffset> chatSentAt = [];

    readonly Dictionary<string, TaskActivity> taskActive = [];
    // A thread something was just typed into, until it is seen busy (or a minute passed): another run due at the same
    // time waits for its turn instead of typing into the same prompt.
    readonly Dictionary<string, DateTimeOffset> typedInto = [];

    /// <summary>Threads a task or a wake-up resumed, and when: while their start is awaited their tile does not take the
    /// keyboard focus when the terminal appears (the run must not pull the focus from what the user is typing in).</summary>
    readonly Dictionary<string, DateTimeOffset> quietStarts = [];

    public bool StartsQuietly(string sessionId) =>
        quietStarts.TryGetValue(sessionId, out var at) && DateTimeOffset.Now - at < ResumeLimit;

    /// <summary>Whether a scheduled task is running in the thread (its run taken and being delivered, or delivered and the
    /// thread still at it): its clock pulses. A wake-up from another thread is not a task.</summary>
    public bool TaskRunningOn(string sessionId) =>
        taskActive.TryGetValue(sessionId, out var active) && !active.Wake || pendingRuns.Values.Any(r => r.Wake is null && r.Task.TargetThreadId == sessionId);

    /// <summary>The thread's status changed: a task's run ends when it is idle again after having been busy.</summary>
    void TaskActivityChanged(string sessionId)
    {
        if (!taskActive.TryGetValue(sessionId, out var activity)) return;
        var status = StatusOf(sessionId);
        if (status is "busy" or "background") activity.SeenBusy = true;
        else if (activity.SeenBusy && status is "idle" or "ended" or "error" or "done")
        {
            EndTaskActivity(sessionId);
            if (status == "idle") endAfterRun[sessionId] = (activity.At, DateTimeOffset.Now);
        }
    }

    /// <summary>"End threads after their scheduled run": a thread idle that long after its run is ended in the host, its
    /// tile kept (as when its Claude exits by itself; Resume, or the next run, starts it again). Not while the user is in
    /// it, has typed or sent in it since the run, a run is waiting for it, or it is not idle (busy, background work,
    /// waiting for an answer); going busy again starts the wait over once it is idle.</summary>
    void EndAfterRuns()
    {
        // A new_chat run's thread still running and idle that nothing follows (Reframe restarted after its run, or its
        // wait was dropped while another run or a message was going in): it is followed again from now. One the user
        // typed or sent in is theirs.
        foreach (var record in State.Sessions.Values)
            if (!endAfterRun.ContainsKey(record.Id) && !taskActive.ContainsKey(record.Id) && Runs(record.Id)
                && StatusOf(record.Id) == "idle" && InputGuard.LastUserKey(record.Id) is null && !chatSentAt.ContainsKey(record.Id)
                && ScheduledTasks.IsRunThread(record, tasks))
                endAfterRun[record.Id] = (DateTimeOffset.MinValue, DateTimeOffset.Now);
        if (endAfterRun.Count == 0) return;
        var minutes = State.Preferences.EndAfterRun;
        var now = DateTimeOffset.Now;
        foreach (var (id, (runAt, idleSince)) in endAfterRun.ToList())
        {
            // A new_chat run's own thread has nothing more to do once idle after its run: it ends after a few minutes.
            var wait = IsRunThread(id) ? RunThreadIdle : minutes;
            if (!Runs(id) || taskActive.ContainsKey(id) || wait <= 0)
            {
                endAfterRun.Remove(id);
                continue;
            }
            if (StatusOf(id) != "idle")
            {
                endAfterRun[id] = (runAt, now);
                continue;
            }
            // Typed or sent in since the run: the user took it over, it stays. Only looked at (in its tile): the wait starts over.
            if (InputGuard.LastUserKey(id) is { } key && key > runAt || chatSentAt.TryGetValue(id, out var sent) && sent > runAt)
            {
                TaskLog($"not ending {id}: the user wrote in it after its run");
                endAfterRun.Remove(id);
                continue;
            }
            if (windows.Values.Any(w => w.IsIn(id)))
            {
                endAfterRun[id] = (runAt, now);
                continue;
            }
            if (now - idleSince < TimeSpan.FromMinutes(wait) || InputGuard.UserOwns(id)
                || pendingRuns.Values.Any(r => r.Task.TargetThreadId == id) || typedInto.ContainsKey(id)) continue;
            endAfterRun.Remove(id);
            if (!HostSessions.TryGetValue(id, out var hosted)) continue;
            TaskLog($"ending {id}: idle {wait} min after its run");
            // Disposed in the host (which then reports no exit); the shell takes it as one, so the tile keeps its card.
            EndInHost(id, hosted);
            Exited(id);
            foreach (var window in windows.Values) window.HostStatusChanged(id);
        }
    }

    void EndTaskActivity(string sessionId)
    {
        if (taskActive.Remove(sessionId)) TasksChanged?.Invoke();
    }

    void ExpireTaskActivity()
    {
        var now = DateTimeOffset.Now;
        foreach (var (id, activity) in taskActive.ToList())
        {
            if (now - activity.At <= (activity.SeenBusy ? TaskWaitLimit : TimeSpan.FromMinutes(2)) && Runs(id)) continue;
            EndTaskActivity(id);
            // The run is over either way (its busy spell may have come before it was recorded): an idle thread can end after it.
            if (Runs(id) && StatusOf(id) == "idle") endAfterRun[id] = (activity.At, now);
        }
    }
    public event Action? TasksChanged;

    static void TaskLog(string message) => Trace.WriteLine($"tasks: {message}");

    void StartTasks()
    {
        if (Fixture is not null || Store is not { ReadOnly: false }) return;
        // The wake-up task is only there while reframe is closed.
        _ = System.Threading.Tasks.Task.Run(RemoveWakeTask);
        try
        {
            Directory.CreateDirectory(TasksDir);
            ReleaseOnUserSend();
            taskWatcher = new FileSystemWatcher(TasksDir)
            {
                IncludeSubdirectories = true,
                NotifyFilter = NotifyFilters.FileName | NotifyFilters.DirectoryName | NotifyFilters.LastWrite,
                Filter = ScheduledTasks.FileName,
            };
            FileSystemEventHandler changed = (_, _) => Ui.InvokeAsync(() => { taskReload?.Stop(); taskReload?.Start(); });
            taskWatcher.Changed += changed;
            taskWatcher.Created += changed;
            taskWatcher.Deleted += changed;
            taskWatcher.Renamed += (_, _) => Ui.InvokeAsync(() => { taskReload?.Stop(); taskReload?.Start(); });
            taskWatcher.EnableRaisingEvents = true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException)
        {
            TaskLog($"cannot watch {TasksDir}: {e.Message}");
        }
        taskReload = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(500) };
        taskReload.Tick += (_, _) =>
        {
            taskReload.Stop();
            ReloadTasks();
        };
        ReloadTasks();
        RestoreWatchWakes();
        // The first look comes after the sessions resumed at start had a moment to come up.
        taskTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(20) };
        taskTimer.Tick += (_, _) =>
        {
            TickTasks();
            ExpireTaskActivity();
            EndAfterRuns();
            CloseEnded();
            DeleteFinishedRuns();
        };
        taskTimer.Start();
    }

    /// <summary>The watch wakes that had not reached their thread when the shell last stopped: queued again as the
    /// watch's own runs (in its thread, or a new one with its model).</summary>
    void RestoreWatchWakes()
    {
        foreach (var task in tasks)
        {
            if (Watches.ReadState(TasksDir, task.Id) is not { Pending: { Count: > 0 } items } state || pendingRuns.ContainsKey(task.Id)) continue;
            try
            {
                Watches.WriteState(TasksDir, task.Id, state with { Pending = null });
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // Not claimed: it stays kept (the watch's checks keep it too) and is given at a later start, once only.
                TaskLog($"watch {task.Id}: the wake kept at the last stop could not be claimed ({e.Message}); it waits for the next start");
                continue;
            }
            pendingRuns[task.Id] = new PendingRun(task, DateTimeOffset.Now) { WatchItems = items };
            TaskLog($"watch {task.Id}: the wake kept at the last stop ({items.Count} items) waits for its thread again");
        }
    }

    public void ReloadTasks()
    {
        tasks = ScheduledTasks.Load(TasksDir);
        TasksChanged?.Invoke();
    }

    /// <summary>The scheduler's tick; whatever it trips on is logged, never allowed to take the shell (and every
    /// terminal in it) down.</summary>
    void TickTasks()
    {
        try
        {
            TickTasksOnce();
        }
        catch (Exception e)
        {
            TaskLog($"tick failed: {e.GetType().Name}: {e.Message}");
        }
    }

    void TickTasksOnce()
    {
        if (Quitting || Connection is not { IsOpen: true, IsObserver: false }) return;
        var now = DateTimeOffset.Now;
        // A watch polls even while its last wake waits for its thread: new items merge into that wake.
        // A paused thread's tasks and watches wait: due, they run once it continues (a watch's new items are still new).
        foreach (var task in tasks.Where(t => t.Active && (t.IsWatch || !pendingRuns.ContainsKey(t.Id)) && !Paused(t.TargetThreadId)))
        {
            var runs = ScheduledTasks.ReadRuns(TasksDir, task.Id);
            if (task.IsWatch)
            {
                if (!watchesRunning.Contains(task.Id) && Watches.NextDue(task, runs, Watches.FailuresOf(Watches.ReadState(TasksDir, task.Id), task)) is { } watchDue && watchDue <= now)
                    PollWatch(task, runs, now);
                continue;
            }
            if (ScheduledTasks.NextDue(task, runs) is not { } due || due > now) continue;
            Take(task, runs, now, $"due {due:yyyy-MM-dd HH:mm:ss}");
        }
        DeliverHeld(now);
        TickCleanup(now);
        TickClientUpdates(now);
        TickImages(now);
        TickPromptHistory(now);
        // Oldest first: the first run to reach a thread that can take a message takes the others waiting with it.
        foreach (var run in pendingRuns.Values.Where(r => !r.Busy).OrderBy(r => r.Order).ToList())
            if (!run.Busy && pendingRuns.ContainsKey(run.Task.Id)) _ = AdvanceAsync(run);
        AdoptRenames(now);
        SyncNames();
        SyncGoals();
        SyncModelChanges();
        WriteThreadMap();
        if (now - prunedHooksAt > TimeSpan.FromHours(1))
        {
            prunedHooksAt = now;
            var known = State.Sessions.Keys.ToHashSet();
            if (Writable) _ = System.Threading.Tasks.Task.Run(() => PruneHooks(known));
        }
    }

    readonly HashSet<string> renaming = [];

    /// <summary>Minutes a new_chat run's thread stays idle after its run before it is ended (and then deleted).</summary>
    const int RunThreadIdle = 5;

    readonly HashSet<string> runThreadsDeleted = [];

    bool IsRunThread(string id) => State.Sessions.TryGetValue(id, out var record) && ScheduledTasks.IsRunThread(record, tasks);

    /// <summary>A new_chat run's thread is deleted once it has ended (after its run, or by itself): its report went to the
    /// task's thread with message_thread, so nothing is left in it. Not one the user wrote in, renamed or is looking at,
    /// one starting, failed to start (its tile says why) or about to be resumed; messages held for it are dropped.</summary>
    void DeleteFinishedRuns()
    {
        if (Quitting || Fixture is not null || !Writable) return;
        if (State.Windows.FirstOrDefault() is not { } home || windows.GetValueOrDefault(home.Id) is not { } shown) return;
        var waiting = pendingRuns.Values.Select(r => r.Task.TargetThreadId).ToHashSet();
        var done = State.Sessions.Values.Where(r => !runThreadsDeleted.Contains(r.Id) && ScheduledTasks.IsRunThread(r, tasks)
            && !Runs(r.Id) && !startsPending.Contains(r.Id) && !startErrors.ContainsKey(r.Id) && !waiting.Contains(r.Id)
            && !taskActive.ContainsKey(r.Id) && InputGuard.LastUserKey(r.Id) is null && !chatSentAt.ContainsKey(r.Id)
            && !windows.Values.Any(w => w.IsIn(r.Id))).Select(r => r.Id).ToList();
        if (done.Count == 0) return;
        foreach (var id in done)
        {
            runThreadsDeleted.Add(id);
            if (State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, id)) is { } window) EndSession(window.Id, id);
            if (HeldMessages.TakeFor(Held, id).Count is > 0 and var dropped)
            {
                SaveHeld();
                TaskLog($"wake: {dropped} held message(s) for the finished run thread {id} dropped");
            }
            TaskLog($"deleting {id}: its scheduled run is over");
            // A durable cron job it made (a watchdog) would outlive it and fire in the folder's other threads.
            if (State.Sessions.TryGetValue(id, out var run) && run.Launch.Provider != "gemini" && WslPaths.Parse(run.Cwd, WslShare) is null
                && File.Exists(Path.Combine(run.Cwd, ".claude", "scheduled_tasks.json")))
                RemoveOrphanCronJobs(run.Cwd, id);
        }
        shown.RetireThreads(done, "delete", confirmed: true);
    }

    /// <summary>When each session's Claude exited while the shell ran (ms since the epoch); a session found ended
    /// counts from its last use.</summary>
    readonly Dictionary<string, long> endedAt = [];

    /// <summary>"Close ended threads after": a thread whose Claude ended that long ago, still in a window, is ended as
    /// its tile's × ends it (the tile goes, the thread stays in the list and can be resumed). Never a running thread, one
    /// starting, one a task or a wake-up is about to resume, or one whose start failed (its tile says why).</summary>
    void CloseEnded()
    {
        var hours = State.Preferences.CloseEndedAfterHours;
        if (hours <= 0 || Quitting || Fixture is not null || !Writable) return;
        var limit = DateTimeOffset.UtcNow.AddHours(-hours).ToUnixTimeMilliseconds();
        var waiting = pendingRuns.Values.Select(r => r.Task.TargetThreadId).ToHashSet();
        foreach (var window in State.Windows.ToList())
            foreach (var id in LayoutActions.WindowSessions(window).ToList())
            {
                if (Runs(id) || startsPending.Contains(id) || startErrors.ContainsKey(id) || waiting.Contains(id)) continue;
                if (!State.Sessions.TryGetValue(id, out var record) || record.Lifecycle != "open") continue;
                var since = endedAt.TryGetValue(id, out var at) ? at : (long)record.LastActiveAt;
                if (since <= 0 || since > limit) continue;
                Trace.WriteLine($"closing: {id} ended more than {hours} h ago");
                EndSession(window.Id, id, closeIfEmpty: false);
            }
    }

    /// <summary>Tells each running, idle Claude Code renamed here its new name with /rename (a busy one at a later
    /// tick; one not running gets it with --name at its next start).</summary>
    public void SyncNames()
    {
        if (Quitting || Connection is not { IsOpen: true, IsObserver: false }) return;
        foreach (var record in State.Sessions.Values.ToList())
            // agy has no /rename (it would take it as a prompt): a Gemini thread's name is Reframe's alone.
            if (record.Launch.Provider != "gemini" && ShellActions.NameToSync(record) is { } name && !renaming.Contains(record.Id) && Runs(record.Id) && StatusOf(record.Id) == "idle")
                _ = RenameRunningAsync(record, name);
    }

    /// <summary>How long after the user sent something in a thread its transcript is checked for a /rename: an Enter held
    /// while Reframe typed a message, or a title written late, is still seen. The reads are incremental.</summary>
    static readonly TimeSpan RenameWatch = TimeSpan.FromSeconds(60);

    readonly HashSet<string> readingTitles = [];

    /// <summary>The name Claude Code had when Reframe last typed /rename into each thread, the name typed, when, and the
    /// transcript's size just before: it may still end with the old title for a moment, so that title is not adopted for
    /// <see cref="RenameSettle"/> unless it was written after that size (the user renamed it back in the CLI).</summary>
    readonly Dictionary<string, (string? Old, string New, DateTimeOffset At, long? Size)> toldName = [];

    static readonly TimeSpan RenameSettle = TimeSpan.FromSeconds(30);

    /// <summary>A /rename the user typed in a thread's CLI renames the thread here too: the threads the user sent something
    /// in within <see cref="RenameWatch"/> are checked for a new custom title in their transcript (Claude and ChatGPT) or
    /// in agy's annotations of the conversation (Gemini). Not while a rename made here is still to be told to the CLI or
    /// being typed: that one wins.</summary>
    void AdoptRenames(DateTimeOffset now)
    {
        var sent = InputGuard.SentSince(now - RenameWatch);
        if (sent.Count == 0 || Fixture is not null || !Writable || Services is not { } services) return;
        foreach (var id in sent)
            if (State.Sessions.TryGetValue(id, out var gemini) && gemini.Launch.Provider == "gemini")
            {
                if (gemini.ClaudeSessionId is { Length: > 0 } && !readingTitles.Contains(id)) _ = AdoptGeminiTitleAsync(gemini);
            }
            else if (State.Sessions.TryGetValue(id, out var record)
                && record.ClaudeSessionId is { Length: > 0 } && WslPaths.Parse(record.Cwd, WslShare) is null
                && !readingTitles.Contains(id) && !renaming.Contains(id) && ShellActions.NameToSync(record) is null)
                _ = AdoptRenameAsync(services, record);
    }

    async Task AdoptRenameAsync(HostServices services, SessionRecord record)
    {
        readingTitles.Add(record.Id);
        try
        {
            var asked = ShellActions.NamesOf(record);
            var conversation = record.ClaudeSessionId!;
            var read = await services.CustomTitleAsync(ClaudeRegistry.Home(), conversation);
            var title = ShellActions.TitleName(read.Title);
            if (title is null || record.ClaudeSessionId != conversation || renaming.Contains(record.Id)
                || !State.Sessions.ContainsKey(record.Id)) return;
            if (toldName.TryGetValue(record.Id, out var told))
            {
                // The CLI has the new name, or this title was written after the rename: it is the user's.
                if (title == told.New || told.Size is { } size && read.ChangedAfter >= size || DateTimeOffset.Now - told.At >= RenameSettle)
                    toldName.Remove(record.Id);
                else if (title == told.Old)
                    return;
            }
            var label = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
            // An automatic label (the folder's name) is not a name another thread is addressed by yet: checked too.
            if (ThreadsNamed(record.Id, title).Any(r => Runs(r.Id)))
            {
                Trace.WriteLine($"rename: {record.Id} renamed \"{title}\" in its CLI, not adopted: a running thread has that name");
                return;
            }
            if (!ShellActions.AdoptClaudeTitle(record, title, asked)) return;
            SaveSoon();
            NameChanged(record.Id);
            Trace.WriteLine($"rename: {record.Id} renamed in its CLI, from \"{label}\" to \"{record.Name}\"");
        }
        catch (HostServiceException e)
        {
            Trace.WriteLine($"rename: {record.Id} title not read: {e.Message}");
        }
        finally
        {
            readingTitles.Remove(record.Id);
        }
    }

    /// <summary>A Gemini thread renamed with agy's /rename: its title becomes the thread's name. agy is never told a name
    /// (Reframe's own renames stay Reframe's, and win over an older agy title).</summary>
    async Task AdoptGeminiTitleAsync(SessionRecord record)
    {
        readingTitles.Add(record.Id);
        try
        {
            var asked = ShellActions.NamesOf(record);
            var conversation = record.ClaudeSessionId!;
            var title = ShellActions.TitleName(await Task.Run(() => Antigravity.Title(conversation)));
            if (title is null || record.ClaudeSessionId != conversation || !State.Sessions.ContainsKey(record.Id)) return;
            var label = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
            if (ThreadsNamed(record.Id, title).Any(r => Runs(r.Id)))
            {
                Trace.WriteLine($"rename: {record.Id} renamed \"{title}\" in agy, not adopted: a running thread has that name");
                return;
            }
            if (!ShellActions.AdoptClaudeTitle(record, title, asked)) return;
            SaveSoon();
            NameChanged(record.Id);
            Trace.WriteLine($"rename: {record.Id} renamed in agy, from \"{label}\" to \"{record.Name}\"");
        }
        finally
        {
            readingTitles.Remove(record.Id);
        }
    }

    async Task RenameRunningAsync(SessionRecord record, string name)
    {
        renaming.Add(record.Id);
        try
        {
            var old = record.ClaudeName;
            // Where the transcript ends now: a title written after it is the user's, not the stale old one.
            long? size = null;
            if (Services is { } services && record.ClaudeSessionId is { Length: > 0 } conversation && WslPaths.Parse(record.Cwd, WslShare) is null)
            {
                try { size = (await services.CustomTitleAsync(ClaudeRegistry.Home(), conversation)).Size; }
                catch (HostServiceException e) { Trace.WriteLine($"rename: {record.Id} transcript not read: {e.Message}"); }
            }
            if (!await TypeIntoAsync(record.Id, "/rename " + name)) return;
            toldName[record.Id] = (old, name, DateTimeOffset.Now, size);
            if (record.Name == name) ShellActions.NameSynced(record, name);
            SaveSoon();
            Trace.WriteLine($"rename: {record.Id} told its name");
        }
        finally
        {
            renaming.Remove(record.Id);
        }
    }

    void Take(ScheduledTask task, TaskRuns runs, DateTimeOffset now, string why)
    {
        ScheduledTasks.WriteRuns(TasksDir, task.Id, runs with { LastRunAt = now.ToUnixTimeMilliseconds(), Runs = runs.Runs + 1 });
        pendingRuns[task.Id] = new PendingRun(task, now) { Before = runs };
        TaskLog($"{task.Id}: run taken ({why})");
        TasksChanged?.Invoke();
    }

    /// <summary>A thread messaged another by name (its <c>message_thread</c> or <c>wake_thread</c> tool): the message is
    /// delivered like a task's run (waiting until it can be typed in, resuming an ended thread); without "resume"
    /// (message_thread's wake false) an ended thread is not resumed: the message is held until it next runs. An older
    /// host posts no "resume": it wakes. Threads sharing the name all get it (only the running ones if any runs), unless
    /// "provider" picks one; the asker is told which got it, or that no thread has the name.</summary>
    async Task WakeThreadAsync(JsonObject hook)
    {
        var askerId = (string?)hook["sessionId"];
        string? Text(string key) => hook["payload"] is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) && s.Trim() is { Length: > 0 } t ? t : null;
        if (askerId is null || !State.Sessions.TryGetValue(askerId, out var asker) || Text("wake") is not { } name || Text("message") is not { } message) return;
        var provider = Text("provider");
        var matches = ThreadsNamed(askerId, name).Where(r => provider is null || ToolProvider(r) == provider).ToList();
        // Several of that name all get it (a copy of a thread, or one per provider), only the running ones if any runs.
        if (matches.Count > 1 && matches.Any(r => Runs(r.Id))) matches = matches.Where(r => Runs(r.Id)).ToList();
        var askerName = StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd);
        if (matches.Count == 0)
        {
            var why = $"no thread{(provider is null ? "" : $" on {provider}")} is named \"{name}\"";
            TaskLog($"wake: {askerId}: {why}");
            if (Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: your message was not delivered: {why}]");
            return;
        }
        // A subthread messaging its opener has reported; an opener messaging its subthread awaits its answer.
        ReportSent(askerId, matches.Select(t => t.Id));
        foreach (var target in matches.Where(t => t.OpenedBy == askerId)) AwaitReport(target.Id, askerId);
        var resume = hook["payload"]?["resume"] is not JsonValue r || !r.TryGetValue<bool>(out var b) || b;
        // message_thread answers it, whatever its provider (a Gemini thread has no SendMessage).
        var by = $"[message from the Reframe thread \"{askerName}\"; answer it with message_thread to \"{askerName}\"]";
        var notes = new List<string>();
        if (matches.Count > 1)
            notes.Add($"{matches.Count} threads are named \"{name}\" and each gets your message: {string.Join(", ", matches.Select(t => $"[{t.Id[..6]}] ({ToolProvider(t)}, {(Runs(t.Id) ? "running" : "ended")})"))}. Give provider, or the id in brackets after the name, to reach one.");
        var runs = new List<PendingRun>();
        foreach (var target in matches)
        {
            var kept = new HeldMessage(target.Id, name, askerId, askerName, $"{by}\n{message}", DateTimeOffset.Now.ToUnixTimeMilliseconds());
            if (!resume && !Runs(target.Id))
            {
                Hold(kept);
                notes.Add($"\"{name}\"{(matches.Count > 1 ? $" [{target.Id[..6]}]" : "")} has ended; your message is kept and given to it when it next starts. Send it with wake: true to start it now.");
                continue;
            }
            runs.Add(WakeRun(kept, resume));
            TaskLog($"wake: {askerId} {(resume ? "wakes" : "messages")} {target.Id}");
        }
        if (notes.Count > 0 && Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: {string.Join(" ", notes)}]");
        await Task.WhenAll(runs.Select(AdvanceAsync));
    }

    /// <summary>The provider as the thread tools name it (openai, claude or gemini).</summary>
    static string ToolProvider(SessionRecord record) => (record.Launch.Provider ?? "chatgpt") switch
    {
        "anthropic" => "claude",
        "gemini" => "gemini",
        _ => "openai",
    };

    /// <summary>A pending run typing <paramref name="message"/> into its thread; without <paramref name="resume"/> it
    /// is held again if the thread has ended by then.</summary>
    PendingRun WakeRun(HeldMessage message, bool resume)
    {
        var task = new ScheduledTask($"wake-{Guid.NewGuid():N}", "heartbeat", message.TargetName, message.Text, "ACTIVE", "", message.TargetId, "important", 0, 0, new Dictionary<string, object>());
        var run = new PendingRun(task, DateTimeOffset.Now)
        {
            Wake = message.Text, AskerId = message.AskerId, HoldIfEnded = resume ? null : message,
            Order = DateTimeOffset.FromUnixTimeMilliseconds(message.HeldAt), Continues = message.Continues,
        };
        // The messages held for a running thread (e.g. kept at the last stop, before the first tick queued them) go into
        // its queue first, so a new one does not pass them.
        if (!Quitting && Runs(message.TargetId) && Held.Any(m => m.TargetId == message.TargetId))
        {
            foreach (var earlier in HeldMessages.TakeFor(Held, message.TargetId)) WakeRun(earlier, resume: earlier.Wake);
            SaveHeld();
        }
        // The shell stops: the queue was already kept for the next start (KeepPendingMessages), so this one is too.
        if (Quitting)
        {
            Hold(message with { Wake = resume });
            return run;
        }
        pendingRuns[task.Id] = run;
        return run;
    }

    void Hold(HeldMessage message)
    {
        Held.Add(message);
        SaveHeld();
        TaskLog($"wake: held for ended {message.TargetId} from {message.AskerId}");
    }

    void SaveHeld()
    {
        try
        {
            HeldMessages.Save(HeldFile, Held);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"held messages not saved: {e.Message}");
        }
    }

    /// <summary>At each tick: the held messages of threads that run now (and those kept with wake, whatever their thread)
    /// become their wake-ups; those held longer than LongMessages.KeepFor are dropped, their senders told.</summary>
    void DeliverHeld(DateTimeOffset now)
    {
        if (Held.Count == 0) return;
        var changed = false;
        // A paused thread's messages wait for Continue, however long: they do not expire meanwhile.
        foreach (var message in HeldMessages.TakeExpired(Held, now, m => Paused(m.TargetId)))
        {
            changed = true;
            TaskLog($"wake: held message for {message.TargetId} expired");
            if (Runs(message.AskerId))
                _ = TypeIntoAsync(message.AskerId, $"[Reframe: your message to \"{message.TargetName}\" was not delivered: it was kept {LongMessages.KeepFor.TotalDays:0} days and \"{message.TargetName}\" did not start.]");
        }
        var runs = new List<PendingRun>();
        foreach (var targetId in Held.Where(m => m.Wake || m.Continues || Runs(m.TargetId)).Select(m => m.TargetId).Distinct().ToList())
            foreach (var message in HeldMessages.TakeFor(Held, targetId))
            {
                changed = true;
                var run = WakeRun(message, resume: message.Wake);
                TaskLog($"wake: held message delivered to {targetId} ({run.Task.Id})");
                runs.Add(run);
            }
        if (changed) SaveHeld();
        // All in the queue first, so the first to go in takes the others with it, oldest first.
        foreach (var run in runs) _ = AdvanceAsync(run);
    }

    /// <summary>The shell stops (an update's restart, Reload, Quit): the messages still waiting for their thread (a
    /// busy one, or one being resumed) are only in memory, so they are held for the next start, as they were sent
    /// (with wake or not). One being typed in right now is not: it may already be in its thread.</summary>
    void KeepPendingMessages()
    {
        var kept = 0;
        foreach (var run in pendingRuns.Values.ToList())
        {
            // Being written (or a new thread being opened for it): not given again. One still waiting for its turn to type
            // is kept (it sees the stop before it writes anything).
            if (run.Busy && (!run.Typing || run.Writing))
            {
                TaskLog($"{run.Task.Id}: was being delivered to {run.Task.TargetThreadId} as the shell stopped");
                if (run.Continues && run.Writing && !run.Superseded) SetPaused(run.Task.TargetThreadId, false, "its Continue was being typed in as the shell stopped", continued: true);
                continue;
            }
            if (KeepSafely(run)) kept++;
        }
        // A new Gemini thread's first prompt not typed in yet: kept as its first message (one being typed is not given again).
        foreach (var (id, waiting) in firstPrompts.Where(f => !f.Value.Giving).ToList())
        {
            if (!State.Sessions.TryGetValue(id, out var record)) continue;
            // Opened without a prompt: nothing to keep (the next start resumes it, with its tools at its first turn).
            if (waiting.Text is null)
            {
                firstPrompts.Remove(id);
                continue;
            }
            var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
            Held.Add(new HeldMessage(id, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), "", "Reframe", waiting.Text, now, KeptSince: now));
            firstPrompts.Remove(id);
            TaskLog($"first prompt: {id} has not had its first prompt yet; kept for the next start");
            kept++;
        }
        if (kept == 0) return;
        SaveHeld();
        TaskLog($"wake: {kept} undelivered message(s) and run(s) kept for the next start");
    }

    /// <summary>A run not given yet, as the shell stops: a message is held (with its first time); a watch's wake,
    /// whose items were already saved as seen, is held as the message it would have typed; a scheduled run is given
    /// back (the task's runs as they were before it was taken), so it is due again at the next start.</summary>
    bool KeepForNextStart(PendingRun run)
    {
        var at = run.Order.ToUnixTimeMilliseconds();
        var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        // A Continue stays one (its thread stays paused, and it goes in first at the next start); a superseded one is dropped.
        if (run.Continues && run.Superseded) { }
        else if (run.Wake is not null)
            Held.Add(new HeldMessage(run.Task.TargetThreadId, run.Task.Name, run.AskerId ?? "", "", run.Wake, at, Wake: run.HoldIfEnded is null, KeptSince: now, Continues: run.Continues));
        else if (run.WatchItems is { } items)
        {
            // Its items are kept with the watch and given again at the next start, as the watch's own run.
            var state = Watches.ReadState(TasksDir, run.Task.Id) ?? new WatchState(Watches.CommandKey(run.Task), new Dictionary<string, string>(), 0);
            // With any kept earlier and not claimed yet (merged, the later line winning).
            Watches.WriteState(TasksDir, run.Task.Id, state with { Pending = Watches.Merge(state.Pending ?? [], items) });
        }
        else if (run.Before is { } before)
            ScheduledTasks.WriteRuns(TasksDir, run.Task.Id, before);
        else return false;
        pendingRuns.Remove(run.Task.Id);
        return true;
    }

    /// <summary><see cref="KeepForNextStart"/>; a file that cannot be written leaves the run as it is and the stop goes on.</summary>
    bool KeepSafely(PendingRun run)
    {
        try
        {
            return KeepForNextStart(run);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{run.Task.Id}: not kept for the next start: {e.Message}");
            return false;
        }
    }

    /// <summary>A Claude Code cron job of one thread fired in another (Claude Code keeps durable jobs per folder), and
    /// the host blocked it there (reframe-host's cron.rs): it is delivered to its own thread like a task's run
    /// (waiting for idle, resuming an ended thread); one whose thread is gone is told as a run that failed. A notice of
    /// missed jobs comes split by thread, the part with the thread's own jobs back to it as it was.</summary>
    async Task HandOffAsync(JsonObject hook)
    {
        if (hook["payload"]?["to"] is not JsonArray to) return;
        var fromId = (string?)hook["sessionId"];
        var from = fromId is not null && State.Sessions.TryGetValue(fromId, out var r) ? StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd) : "another thread";
        var runs = new List<PendingRun>();
        foreach (var item in to)
        {
            if (item?["owner"] is not JsonValue o || !o.TryGetValue<string>(out var owner) || item["prompt"] is not JsonValue p || !p.TryGetValue<string>(out var prompt)) continue;
            if (!State.Sessions.ContainsKey(owner))
            {
                // Its thread was deleted (a task run's thread leaves its watchdog job behind): nobody can take it, and it
                // would fire again every time. It is taken out of the folder's jobs, as CronDelete would.
                RemoveOrphanCronJobs(fromId is not null && State.Sessions.TryGetValue(fromId, out var at) ? at.Cwd : null, owner);
                continue;
            }
            var wake = owner == fromId ? prompt : $"[Reframe: this scheduled job of yours came up in the thread \"{from}\", which did not run it; it is yours]\n{prompt}";
            // As a wake-up (resumed if ended): in its queue after what was held for it.
            var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
            var run = WakeRun(new HeldMessage(owner, "Scheduled job", "", from, wake, now, KeptSince: now), resume: true);
            TaskLog($"handoff: a job of {owner} came up in {fromId} ({run.Task.Id})");
            runs.Add(run);
        }
        foreach (var run in runs) await AdvanceAsync(run);
    }

    /// <summary>Takes the durable cron jobs of the deleted thread <paramref name="ownerId"/> out of <paramref
    /// name="folder"/>'s <c>.claude/scheduled_tasks.json</c> (<see cref="OrphanCronJobs"/>).</summary>
    void RemoveOrphanCronJobs(string? folder, string ownerId)
    {
        if (string.IsNullOrEmpty(folder) || WslPaths.Parse(folder, WslShare) is not null)
        {
            TaskLog($"handoff: a job of the deleted thread {ownerId} came up in {folder ?? "an unknown folder"}; not removed (not a Windows folder)");
            return;
        }
        var file = Path.Combine(folder, ".claude", "scheduled_tasks.json");
        try
        {
            var (text, removed) = OrphanCronJobs.Without(File.ReadAllText(file), ownerId);
            if (text is null)
            {
                TaskLog($"cron: no job of the deleted thread {ownerId} in {file}");
                return;
            }
            var temp = file + ".reframe.tmp";
            File.WriteAllText(temp, text);
            File.Move(temp, file, overwrite: true);
            TaskLog($"handoff: removed the cron job(s) {string.Join(", ", removed)} of the deleted thread {ownerId} from {file}");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"handoff: the job(s) of the deleted thread {ownerId} could not be removed from {file}: {e.Message}");
        }
    }

    /// <summary>Run now (the Tasks dialog): taken at once, the schedule going on from now.</summary>
    public void RunTaskNow(ScheduledTask task)
    {
        if (task.IsWatch)
        {
            if (!watchesRunning.Contains(task.Id)) PollWatch(task, ScheduledTasks.ReadRuns(TasksDir, task.Id), DateTimeOffset.Now);
            return;
        }
        if (pendingRuns.ContainsKey(task.Id)) return;
        Take(task, ScheduledTasks.ReadRuns(TasksDir, task.Id), DateTimeOffset.Now, "run now");
        if (pendingRuns.TryGetValue(task.Id, out var run)) _ = AdvanceAsync(run);
    }

    async Task AdvanceAsync(PendingRun run)
    {
        // A caller holding a run across a wait (another thread's message to its sender first) may find it given or
        // replaced meanwhile: only the run still waiting under its id, and not being given, goes on.
        if (run.Busy || !pendingRuns.TryGetValue(run.Task.Id, out var current) || current != run) return;
        if (Quitting)
        {
            if (KeepSafely(run)) SaveHeld();
            return;
        }
        run.Busy = true;
        try
        {
            var task = run.Task;
            if (!State.Sessions.TryGetValue(task.TargetThreadId, out var record))
            {
                Finish(run, false, "its thread is not in Reframe any more");
                return;
            }
            // Paused from the top bar: it waits, not resumed nor typed into, until Continue (no time limit meanwhile).
            // Continue itself goes on, and takes what waited with it.
            if (record.PausedAt is not null && !run.Continues)
            {
                if (run.WaitedFor != "paused") TaskLog($"{task.Id}: waits: its thread is paused");
                run.WaitedFor = "paused";
                run.WaitingSince = DateTimeOffset.Now;
                if (run.ResumedAt is not null) run.ResumedAt = DateTimeOffset.Now;
                return;
            }
            // A ChatGPT thread (or a new_chat run's ChatGPT thread) has no model while the proxy does not answer: what
            // is typed in then only fails with a connection error (after a reboot, Reframe starts before the proxy).
            // It waits, without the busy thread's time limit, until a check sees the proxy answer.
            if ((record.Launch.Provider ?? "chatgpt") == "chatgpt" && ProxyHolds)
            {
                if (run.WaitedFor != "proxy") TaskLog($"{task.Id}: waits: the proxy does not answer");
                run.WaitedFor = "proxy";
                run.WaitingSince = DateTimeOffset.Now;
                if (run.ResumedAt is not null) run.ResumedAt = DateTimeOffset.Now;
                return;
            }
            if (task.NewChat)
            {
                var window = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, record.Id)) ?? State.Windows.FirstOrDefault();
                if (window is null)
                {
                    Finish(run, false, "no window to open the new thread in");
                    return;
                }
                var defaults = NewSession.DefaultsFor(State.Preferences, record.Launch.Provider ?? "chatgpt");
                // The task's thread's own choices; what it has from the defaults (or not at all) is the defaults' now, and follows them.
                var follows = NewSession.FollowFields.Where(f => record.Launch.FollowsDefaults?.Contains(f) == true || f switch
                {
                    "model" => record.Launch.Model is null,
                    "effort" => record.Launch.Effort is null,
                    _ => record.Launch.PermissionMode is null,
                }).ToList();
                // The task's own model and effort (a cheaper run) take the place of the thread's, and do not follow the defaults.
                if (task.Model is not null) follows.Remove("model");
                if (task.Effort is not null) follows.Remove("effort");
                var parent = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
                var text = ScheduledTasks.ChildRunHeader(task.Name, parent) + "\n" + RunTextOf(run);
                // A prompt longer than a new thread takes goes through a file, as a long message typed in does.
                var newName = ScheduledTasks.RunThreadName(task, run.Since);
                if (text.Length > NewSession.MaxPrompt) text = ThroughFile(record, text, out _, newName);
                var request = new NewSessionRequest(record.Cwd, record.Launch.Provider ?? "chatgpt", newName,
                    Model: task.Model ?? (follows.Contains("model") ? defaults.Model : record.Launch.Model),
                    Effort: task.Effort ?? (follows.Contains("effort") ? defaults.Effort : record.Launch.Effort),
                    PermissionMode: follows.Contains("permissionMode") ? defaults.PermissionMode : record.Launch.PermissionMode,
                    InitialPrompt: text, Follows: follows, OpenedBy: record.Id);
                var before = State.Sessions.Keys.ToHashSet();
                // Until the new thread is made (its spawn plan comes first), a quit keeps the run for the next start; once
                // it is, the run is given.
                run.Typing = true;
                var (error, _) = await CreateSessionAsync(window.Id, request, _ => false, quiet: true, commit: () =>
                {
                    if (Quitting) return false;
                    run.Writing = true;
                    return true;
                });
                // The shell stops and the thread was not made: the run stays as it is (Typing) for KeepPendingMessages,
                // or was kept already; it is not accounted here.
                if (Quitting && !run.Writing) return;
                run.Typing = false;
                if (error == "quitting") return;
                Finish(run, error is null, error is null ? "started a new thread" : $"the new thread did not start: {error}");
                // The new thread's run: it ends, as a run in the task's own thread does, once it is done and idle.
                if (error is null && State.Sessions.Keys.FirstOrDefault(k => !before.Contains(k)) is { } made)
                    taskActive[made] = new TaskActivity(DateTimeOffset.Now);
                return;
            }
            if (Runs(record.Id))
            {
                if (typedInto.TryGetValue(record.Id, out var typedAt))
                {
                    if (DateTimeOffset.Now - typedAt < TimeSpan.FromMinutes(1)) return;
                    typedInto.Remove(record.Id);
                }
                // The user writes in the thread: the run waits (typed in, it would be sent with their half-written prompt).
                if (InputGuard.UserOwns(record.Id))
                {
                    if (!run.WaitedForUser) TaskLog($"{task.Id}: waits: the user is writing in its thread");
                    run.WaitedForUser = true;
                    return;
                }
                if (CanTypeInNow(record))
                {
                    typedInto[record.Id] = DateTimeOffset.Now;
                    // The other messages waiting for this thread go in with this one, oldest first (one sent just now
                    // does not pass those that waited, e.g. while the thread was paused). One a minute, a busy thread
                    // with many reporting children got its reports an hour late.
                    var waiting = run.Wake is null ? new List<PendingRun> { run } : pendingRuns.Values.Where(r => r == run || !r.Busy && r.Wake is not null
                        && r.Task.TargetThreadId == record.Id).OrderBy(r => r.Order).ToList();
                    var batch = new List<PendingRun>();
                    var parts = new List<string>();
                    var files = new List<string?>();
                    foreach (var next in waiting)
                    {
                        // A message over the inline limit goes in as a short line naming its file: room for one more.
                        if (batch.Count > 0 && parts.Sum(p => p.Length) > BatchedMessagesLimit - LongMessages.InlineLimit) break;
                        parts.Add(ThroughFile(record, RunTextOf(next), out var file));
                        files.Add(file);
                        batch.Add(next);
                        next.Busy = true;
                        next.Typing = true;
                    }
                    if (batch.Count > 1) TaskLog($"{task.Id}: {batch.Count} waiting messages for {record.Id} go in together");
                    var continues = batch.Any(b => b.Continues);
                    Typed typed;
                    try
                    {
                        // Checked again just before it is written (the thread may have turned busy, been paused or the
                        // shell begun to stop while it waited for its turn).
                        typed = await TypeInAsync(record.Id, string.Join("\n\n", parts), requeue: false, continues: continues,
                            ready: () => CanTypeInNow(record) && !batch.Any(b => b.Superseded), writing: () => batch.ForEach(b => b.Writing = true));
                    }
                    finally
                    {
                        foreach (var other in batch)
                        {
                            other.Typing = false;
                            other.Writing = false;
                            if (other != run) other.Busy = false;
                        }
                    }
                    if (typed != Typed.Yes) typedInto.Remove(record.Id);
                    if (typed == Typed.Held)
                    {
                        // Nothing written: the runs stay in the queue as they are, for a later turn (a superseded Continue
                        // is dropped).
                        foreach (var dropped in batch.Where(b => b.Superseded)) pendingRuns.Remove(dropped.Task.Id);
                        TaskLog($"{task.Id}: not typed yet: its thread could not take it when its turn came");
                        return;
                    }
                    if (typed == Typed.Yes) foreach (var f in files) MessageFileDelivered(record.Id, f);
                    foreach (var done in batch) Finish(done, typed == Typed.Yes, typed == Typed.Yes ? "delivered" : "could not type into its thread");
                    if (continues && typed == Typed.Yes && !batch.Any(b => b.Continues && b.Superseded))
                        SetPaused(record.Id, false, "its Continue was typed in", continued: true);
                }
                // Continue waits as long as the pause does (given up, it would leave the thread paused).
                else if (!run.Continues && DateTimeOffset.Now - run.WaitingSince > TaskWaitLimit) Finish(run, false, "its thread stayed busy for 12 hours");
                else if ((AwaitsFirstPrompt(record.Id) ? "waiting for its first prompt" : StatusOf(record.Id)) is var status && status != run.WaitedFor)
                {
                    TaskLog($"{task.Id}: waits: its thread is {status}");
                    run.WaitedFor = status;
                }
                return;
            }
            // Continue for a thread that ended meanwhile: only unmarked, as Continue does for an ended thread.
            if (run.Continues)
            {
                pendingRuns.Remove(task.Id);
                if (!run.Superseded) SetPaused(record.Id, false, "Continue: its thread has ended", continued: true);
                return;
            }
            if (run.HoldIfEnded is { } again)
            {
                pendingRuns.Remove(task.Id);
                // Its 14 days start again: it waited in the queue (perhaps paused) meanwhile.
                Hold(again with { KeptSince = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
                return;
            }
            if (run.ResumedAt is { } resumed)
            {
                if (DateTimeOffset.Now - resumed > ResumeLimit) Finish(run, false, "its thread did not start again");
                return;
            }
            // Ended: resumed (in the window that has it, else placed in the first, without taking the focus).
            var owner = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, record.Id));
            if (owner is null && State.Windows.FirstOrDefault() is { } first && windows.TryGetValue(first.Id, out var shown))
            {
                shown.PlaceSessionQuietly(record.Id);
                owner = first;
            }
            if (owner is null)
            {
                Finish(run, false, "no window to resume its thread in");
                return;
            }
            run.ResumedAt = DateTimeOffset.Now;
            TaskLog($"{task.Id}: resuming {record.Id} for the run");
            quietStarts[record.Id] = DateTimeOffset.Now;
            Resume(owner.Id, record.Id);
        }
        catch (Exception e)
        {
            // A new thread's plan failing as the shell stops: kept for the next start, not accounted as failed.
            if (Quitting && run.Typing && !run.Writing) TaskLog($"{run.Task.Id}: {e.Message} as the shell stopped; kept for the next start");
            else Finish(run, false, $"failed: {e.Message}");
        }
        finally
        {
            run.Busy = false;
        }
    }

    /// <summary>What a run types in: a wake-up's text, a watch's new items, else the task's prompt.</summary>
    static string RunTextOf(PendingRun run) =>
        run.Wake ?? (run.WatchItems is { } items ? Watches.WakeText(run.Task, items) : ScheduledTasks.RunText(run.Task));

    /// <summary>Where long messages for threads are kept (<see cref="LongMessages"/>).</summary>
    public static string MessagesDir => Path.Combine(App.ProfileDir, "messages");

    /// <summary>A long message goes to a file and the thread gets a line naming it (as a WSL thread reaches it); a short
    /// one, or one whose file could not be written, is typed in as it is. The file names the thread it is for
    /// (<paramref name="recipient"/>, else <paramref name="record"/>'s name); <paramref name="file"/> is its path. A message
    /// for <paramref name="record"/> itself goes in its inbox, for the read_message tool; one for a thread still to be
    /// made (<paramref name="recipient"/>) in the shared folder.</summary>
    static string ThroughFile(SessionRecord record, string text, out string? file, string? recipient = null, int inlineLimit = LongMessages.InlineLimit)
    {
        file = null;
        try
        {
            var distro = WslPaths.Parse(record.Cwd)?.Distro;
            Func<string, string>? reader = distro is null ? null : p => WslPaths.LinuxPathOf(p, distro, WslPaths.DefaultMountRoot) ?? p;
            string? written = null;
            var prepared = LongMessages.Prepare(text, MessagesDir, DateTimeOffset.Now, reader,
                recipient ?? StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), p => written = p, inlineLimit,
                inbox: recipient is null ? record.Id : null);
            file = written;
            if (prepared != text) TaskLog($"{record.Id}: a message of {text.Length} characters goes through a file");
            return prepared ?? text;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{record.Id}: the long message's file was not written ({e.Message}); typed in as it is");
            return text;
        }
    }

    /// <summary>Whether a message can be typed into a running thread now. An idle thread takes it. A busy Claude Code
    /// thread (Anthropic or ChatGPT route), working or idle with background work, queues it for its next step, as when the user types while it works: most
    /// threads are rarely idle, so it is not kept waiting, unless the user is in that thread's tile. Never while the
    /// thread asks something (a permission or a question: typing would answer it), nor into a busy Gemini thread (agy
    /// does not queue what is typed). A Gemini thread with background work takes it: its turn ended at its prompt while
    /// its background tasks go on (a Stop not fully idle). A new Gemini thread takes none before its first prompt.</summary>
    bool CanTypeInNow(SessionRecord record) => !AwaitsFirstPrompt(record.Id) && StatusOf(record.Id) switch
    {
        "idle" => true,
        "background" when record.Launch.Provider == "gemini" => true,
        "busy" or "background" => record.Launch.Provider != "gemini" && !windows.Values.Any(w => w.IsIn(record.Id)),
        _ => false,
    };

    void Finish(PendingRun run, bool delivered, string result)
    {
        var task = run.Task;
        // No longer the task's run (kept for the next start, moved or deleted meanwhile): nothing is accounted.
        if (!pendingRuns.TryGetValue(task.Id, out var current) || current != run)
        {
            TaskLog($"{task.Id}: {result}; the run was no longer waiting (kept for the next start, moved or deleted), so it is not counted");
            return;
        }
        pendingRuns.Remove(task.Id);
        if (run.Wake is not null)
        {
            TaskLog($"{task.Id}: {result}");
            if (!delivered) toasts?.Show(task.TargetThreadId, $"Could not wake: {task.Name}", result);
            // A thread woken (resumed) only for the message may end again once it has answered; one already running stays.
            if (delivered && run.ResumedAt is not null && !taskActive.ContainsKey(task.TargetThreadId))
                taskActive[task.TargetThreadId] = new TaskActivity(DateTimeOffset.Now, wake: true);
            // The sender is told too, so it can send again instead of waiting for an answer that cannot come.
            if (!delivered && run.AskerId is { } asker && Runs(asker))
                _ = TypeIntoAsync(asker, $"[Reframe: your message to \"{task.Name}\" was not delivered: {result}. Send it again with message_thread if it is still needed.]");
            return;
        }
        var runs = ScheduledTasks.ReadRuns(TasksDir, task.Id);
        // A run that was not delivered does not use up one of the task's runs (COUNT); its time stays taken, so it is not
        // tried again at once.
        ScheduledTasks.WriteRuns(TasksDir, task.Id, runs with
        {
            LastResult = result, LastResultAt = DateTimeOffset.Now.ToUnixTimeMilliseconds(), Runs = delivered ? runs.Runs : Math.Max(0, runs.Runs - 1),
        });
        TaskLog($"{task.Id}: {result}");
        // The prompt may have made it busy before this (the hook comes while the delivery finishes): that counts as seen.
        if (delivered && !task.NewChat)
            taskActive[task.TargetThreadId] = new TaskActivity(DateTimeOffset.Now) { SeenBusy = StatusOf(task.TargetThreadId) is "busy" or "background" };
        TasksChanged?.Invoke();
        var tell = delivered ? task.NotificationPolicy == "all" : true;
        if (tell) toasts?.Show(task.TargetThreadId, delivered ? $"Scheduled task: {task.Name}" : $"Scheduled task not run: {task.Name}", result);
    }

    /// <summary>A message the user wrote in the chat view: typed into the running thread as Reframe's own messages are.</summary>
    public async Task<bool> SendChatMessageAsync(string sessionId, string text, HostTerminalConnection? own)
    {
        var running = Runs(sessionId);
        // Declined before anything changes (the pause and its Continue stay as they are; the chat view keeps the text):
        // the shell stops, or Reframe is typing a message into the thread right now.
        if (Quitting || running && own is not null && InputGuard.Held(sessionId))
        {
            TaskLog($"chat: {text.Length} characters to {sessionId} not sent: {(Quitting ? "the shell stops" : "Reframe is typing a message into it")}");
            return false;
        }
        chatSentAt[sessionId] = DateTimeOffset.Now;
        SetPaused(sessionId, false, "the user wrote to it in the chat view");
        var sent = false;
        if (running && own is not null)
        {
            // Through the tile's own terminal connection, as the keys the user types go (a paste, then Enter). A quit
            // waits until the Enter is written, as for any message being written.
            writesBeforeEnter++;
            try
            {
                await own.PasteAsync(text);
                await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
                await own.WriteInputAsync("\r");
                sent = true;
            }
            catch (Exception e)
            {
                TaskLog($"chat: writing to {sessionId} failed: {e.Message}");
            }
            finally
            {
                WriteEntered();
            }
        }
        else if (running) sent = await TypeIntoAsync(sessionId, text, queued: false);
        TaskLog($"chat: {text.Length} characters to {sessionId}: {(sent ? "typed" : running ? "typing failed" : "not running")}");
        return sent;
    }

    /// <summary>Types the text into the thread (a bracketed paste, then Enter a moment later), through a view of its own.
    /// Reframe's own messages (queued) wait in the thread's queue while the user writes in it; the user's own (a
    /// broadcast, the chat view's) do not.</summary>
    async Task<bool> TypeIntoAsync(string sessionId, string text, bool interrupt = false, bool queued = true) =>
        await TypeInAsync(sessionId, text, interrupt, queued) != Typed.No;

    /// <summary>What became of a message for a thread: typed in, not typed, or not written and waiting (in the thread's
    /// queue as a notice; with <c>requeue</c> false, the caller keeps it).</summary>
    enum Typed { No, Yes, Held }

    /// <summary><see cref="TypeIntoAsync"/>, telling a message held back by a pause from one typed in. Reframe's own
    /// (queued) messages for a paused thread wait in its queue, checked again once it is their turn to type (the
    /// thread may have been paused while they waited); /goal waits for Continue (not given), other slash commands such as
    /// /model or /rename go in (they start no turn); a Gemini thread's starting message too.</summary>
    async Task<Typed> TypeInAsync(string sessionId, string text, bool interrupt = false, bool queued = true, bool requeue = true,
        bool continues = false, Func<bool>? ready = null, Action? writing = null)
    {
        // Not written, for certain: a queued batch (requeue false) stays in the queue.
        var notWritten = requeue ? Typed.No : Typed.Held;
        // The host that runs the thread: an older host keeps the threads it ran before Reframe was updated.
        if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return notWritten;
        if (queued && !continues && HeldBack(sessionId, text, requeue) is { } early) return early;
        // Reframe's own note when the prompt is not free (the user writes in the thread, or another message is being
        // typed in): it waits in the thread's queue (kept over a restart) instead of in memory here.
        if (queued && requeue && !text.StartsWith('/') && text != Starting && !InputGuard.Free(sessionId)
            && State.Sessions.TryGetValue(sessionId, out var busyTarget))
        {
            QueueNotice(busyTarget, text, InputGuard.UserOwns(sessionId) ? "the user is writing in its thread" : "another message is being typed in");
            return Typed.Held;
        }
        if (queued && InputGuard.UserOwns(sessionId)) TaskLog($"typing into {sessionId} waits: the user is writing in it");
        // The user's own typing into this thread waits until the message is in.
        using var hold = queued ? await InputGuard.TakeAsync(sessionId) : InputGuard.Hold(sessionId);
        if (!connection.IsOpen || !Runs(sessionId)) return notWritten;
        var view = connection.CreateView(sessionId);
        var beforeEnter = false;
        try
        {
            await view.OpenAsync();
            // The last check, with nothing awaited between it and the writing.
            if (queued && LastCheck(sessionId, text, requeue, continues, ready) is { } late) return late;
            writing?.Invoke();
            writesBeforeEnter++;
            beforeEnter = true;
            if (interrupt)
            {
                await view.InputAsync(Broadcast.Background);
                await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
            }
            // An idle thread shows it took the prompt by turning busy (UserPromptSubmit). A long paste into a big
            // session can still be read in when Enter comes, and that Enter is lost: it is pressed again while the
            // prompt waits (an Enter on an empty prompt does nothing). A slash command (/rename, /model) runs in Claude
            // Code itself and never turns the thread busy: it is not waited for.
            var idle = StatusOf(sessionId) == "idle" && !text.StartsWith('/');
            var taken = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            if (idle) submitWaits[sessionId] = taken;
            await view.InputAsync("\u001b[200~" + text + "\u001b[201~");
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
            await view.InputAsync("\r");
            beforeEnter = false;
            WriteEntered();
            if (!idle) return Typed.Yes;
            for (var attempt = 1; ; attempt++)
            {
                if (await System.Threading.Tasks.Task.WhenAny(taken.Task, System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(5))) == taken.Task)
                {
                    if (attempt > 1) TaskLog($"typing into {sessionId}: taken after Enter number {attempt} ({text.Length} characters)");
                    return Typed.Yes;
                }
                if (attempt == 4 || !Runs(sessionId)) break;
                await view.InputAsync("\r");
            }
            if (submitWaits.GetValueOrDefault(sessionId) == taken) submitWaits.Remove(sessionId);
            TaskLog($"typing into {sessionId}: the prompt was not taken ({text.Length} characters; still {StatusOf(sessionId)} after 4 Enters)");
            return Typed.No;
        }
        catch (Exception e)
        {
            Trace.WriteLine($"typing into {sessionId} failed: {e.Message}");
            TaskLog($"typing into {sessionId} failed: {e.Message}");
            return Typed.No;
        }
        finally
        {
            if (beforeEnter) WriteEntered();
            view.Close();
            if (queued && PromptHistory.IsReframes(text)) PruneHistorySoon();
        }
    }

    /// <summary>Messages being written that have not had their first Enter yet (<see cref="DrainWritesAsync"/>).</summary>
    int writesBeforeEnter;
    TaskCompletionSource? writesDrained;

    void WriteEntered()
    {
        if (--writesBeforeEnter == 0) writesDrained?.TrySetResult();
    }

    /// <summary>Waits (at most <paramref name="max"/>) for the messages being written to have their first Enter.</summary>
    async Task DrainWritesAsync(TimeSpan max)
    {
        if (writesBeforeEnter <= 0) return;
        TaskLog($"quit: waits for {writesBeforeEnter} message(s) being written to have their Enter");
        writesDrained = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        await System.Threading.Tasks.Task.WhenAny(writesDrained.Task, System.Threading.Tasks.Task.Delay(max));
        writesDrained = null;
    }

    /// <summary>The prompts holding what the user wrote and did not send, kept when the shell stops: their sessions run on
    /// in the host, prompts and all, and a restarted shell must not type a message (and Enter) into them.</summary>
    string UnsentDraftsFile => Path.Combine(App.ProfileDir, UnsentDrafts.FileName);

    void KeepUnsentDrafts()
    {
        if (Fixture is not null || !Writable) return;
        var kept = InputGuard.Unsent().Where(HostSessions.ContainsKey).Select(id => new UnsentDrafts.Entry(id, HostSessions[id].Pid))
            .Where(e => e.Pid > 0).ToList();
        try
        {
            UnsentDrafts.Save(UnsentDraftsFile, kept);
            if (kept.Count > 0) TaskLog($"quit: {kept.Count} unsent prompt(s) of the user kept as theirs for the next start");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"quit: the unsent prompts were not kept: {e.Message}");
        }
    }

    /// <summary>At the start, before anything is typed: the prompts the user left unsent in sessions still running (the
    /// same process) stay theirs until they send or clear them.</summary>
    void RestoreUnsentDrafts()
    {
        if (Fixture is not null || !Writable) return;
        foreach (var entry in UnsentDrafts.Read(UnsentDraftsFile))
            if (HostSessions.TryGetValue(entry.SessionId, out var hosted) && hosted.Pid == entry.Pid && hosted.ExitCode is null)
            {
                InputGuard.Restore(entry.SessionId);
                TaskLog($"start: {entry.SessionId} still holds the user's unsent prompt; messages for it wait until it is sent or cleared");
            }
    }

    /// <summary>A start that fails: the messages taken for threads meanwhile (a wake from a hook, the older ones held
    /// for that thread) go back to the held messages, as a quit keeps them.</summary>
    public async Task KeepWhatWaitsAfterFailedStartAsync()
    {
        Quitting = true;
        if (Fixture is not null || !Writable) return;
        // A message already being written goes in up to its Enter first, as at a quit.
        await DrainWritesAsync(TimeSpan.FromSeconds(3));
        try
        {
            KeepPendingMessages();
        }
        catch (Exception e)
        {
            TaskLog($"start failed: the waiting messages were not kept: {e.Message}");
        }
    }

    /// <summary>The start is done: the kept prompts were restored (a start that fails before this keeps the file for
    /// the next one).</summary>
    void ForgetUnsentDraftsFile()
    {
        if (Fixture is not null || !Writable) return;
        try
        {
            UnsentDrafts.Save(UnsentDraftsFile, []);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"start: the kept unsent prompts' file was not removed: {e.Message}");
        }
    }

    /// <summary>Just before a queued message is written: the shell stopping keeps it (in the queue for the next start), a
    /// thread that can no longer take it (<paramref name="ready"/>) or was paused meanwhile leaves it waiting.</summary>
    Typed? LastCheck(string sessionId, string text, bool requeue, bool continues, Func<bool>? ready)
    {
        if (Quitting)
        {
            if (!requeue) return Typed.Held;
            if (text.StartsWith('/') || text == Starting) return Typed.No;
            if (State.Sessions.TryGetValue(sessionId, out var record)) QueueNotice(record, text, "the shell stops");
            return Typed.Held;
        }
        if (ready?.Invoke() == false) return Typed.Held;
        return continues ? null : HeldBack(sessionId, text, requeue);
    }

    // ---------- the tasks dialog's changes ----------

    public void SetTaskStatus(ScheduledTask task, bool active) => ChangeTask(task, new Dictionary<string, object> { ["status"] = active ? "ACTIVE" : "PAUSED" });

    public void ChangeTask(ScheduledTask task, IReadOnlyDictionary<string, object> changes)
    {
        try
        {
            ScheduledTasks.Update(TasksDir, task, changes, DateTimeOffset.Now.ToUnixTimeMilliseconds());
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{task.Id}: not saved: {e.Message}");
        }
        ReloadTasks();
    }

    /// <summary>Hands a task to another thread: it runs there from now on.</summary>
    public void MoveTask(ScheduledTask task, string threadId)
    {
        if (task.TargetThreadId == threadId) return;
        pendingRuns.Remove(task.Id);
        TaskLog($"{task.Id}: moved from {task.TargetThreadId} to {threadId}");
        ChangeTask(task, new Dictionary<string, object> { ["target_thread_id"] = threadId });
    }

    /// <summary>A task made in the tasks panel of a thread (as a thread's schedule_task makes one).</summary>
    public void CreateTask(string threadId, IReadOnlyDictionary<string, object> chosen)
    {
        try
        {
            var fields = ScheduledTasks.NewTask(TasksDir, threadId, chosen, DateTimeOffset.Now.ToUnixTimeMilliseconds());
            ScheduledTasks.Save(TasksDir, fields);
            TaskLog($"{fields["id"]}: made for {threadId} in the tasks panel");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"new task not saved: {e.Message}");
        }
        ReloadTasks();
    }

    public void DeleteTask(ScheduledTask task)
    {
        pendingRuns.Remove(task.Id);
        try
        {
            ScheduledTasks.Delete(TasksDir, task.Id);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{task.Id}: not deleted: {e.Message}");
        }
        ReloadTasks();
    }

    /// <summary>The Codex automations whose thread has the name of one of reframe's (read only; Codex's files are
    /// never changed).</summary>
    public List<ScheduledTasks.CodexCandidate> CodexTasks()
    {
        var codexHome = Environment.GetEnvironmentVariable("CODEX_HOME") is { Length: > 0 } h ? h
            : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".codex");
        var index = Path.Combine(codexHome, "session_index.jsonl");
        if (!File.Exists(index)) return [];
        try
        {
            var names = ScheduledTasks.CodexThreadNames(File.ReadLines(index));
            var sessions = State.Sessions.Values.Select(r => (r.Id, StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd)));
            return ScheduledTasks.CodexCandidates(ScheduledTasks.Load(Path.Combine(codexHome, "automations")), names, sessions, tasks);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"codex tasks not read: {e.Message}");
            return [];
        }
    }

    public void ImportCodexTasks(IEnumerable<ScheduledTasks.CodexCandidate> chosen)
    {
        var taken = tasks.Select(t => t.Id).ToHashSet();
        foreach (var candidate in chosen)
        {
            var fields = ScheduledTasks.Imported(candidate, taken, DateTimeOffset.Now.ToUnixTimeMilliseconds());
            taken.Add((string)fields["id"]);
            try
            {
                ScheduledTasks.Save(TasksDir, fields);
                // The schedule goes on from now: what Codex missed does not run here at once.
                ScheduledTasks.WriteRuns(TasksDir, (string)fields["id"], new TaskRuns(DateTimeOffset.Now.ToUnixTimeMilliseconds(), 0, "imported from Codex", null));
                TaskLog($"imported codex task {candidate.Task.Id} as {fields["id"]} for {candidate.SessionId}");
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                TaskLog($"codex task {candidate.Task.Id} not imported: {e.Message}");
            }
        }
        ReloadTasks();
    }

    // ---------- waking reframe ----------

    static (int Exit, string Output) Schtasks(params string[] args)
    {
        var info = new ProcessStartInfo("schtasks.exe") { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
        foreach (var a in args) info.ArgumentList.Add(a);
        using var process = Process.Start(info);
        if (process is null) return (-1, "not started");
        // Both pipes drain at once: reading stdout to its end first could wait forever on a child blocked writing a full stderr.
        var output = process.StandardOutput.ReadToEndAsync();
        var error = process.StandardError.ReadToEndAsync();
        if (!process.WaitForExit(10_000))
        {
            try { process.Kill(); } catch (InvalidOperationException) { }
            return (-1, "timed out");
        }
        return (process.ExitCode, (output.Result + error.Result).Trim());
    }

    static void RemoveWakeTask()
    {
        try
        {
            var name = ScheduledTasks.WakeTaskName(App.ProfileDir);
            if (Schtasks("/Query", "/TN", name).Exit != 0) return;
            var (exit, output) = Schtasks("/Delete", "/TN", name, "/F");
            TaskLog(exit == 0 ? "wake-up task removed" : $"wake-up task not removed: {output}");
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            TaskLog($"wake-up task not checked: {e.Message}");
        }
    }

    /// <summary>At quit: with the setting on, the wake-up task for the next run due.</summary>
    void LeaveWakeTask()
    {
        if (Fixture is not null || Store is not { ReadOnly: false } || !State.Preferences.WakeForTasks || Environment.ProcessPath is not { } exe) return;
        if (noWakeTask)
        {
            TaskLog("no wake-up task: a new shell starts now");
            return;
        }
        var next = tasks.Where(t => t.Active).Select(t => ScheduledTasks.NextDue(t, ScheduledTasks.ReadRuns(TasksDir, t.Id)))
            .OfType<DateTimeOffset>().DefaultIfEmpty().Min();
        if (next == default)
        {
            TaskLog("no wake-up task: nothing scheduled");
            return;
        }
        // A run already due (one not delivered before the quit) does not start Reframe again right after you quit it.
        var soonest = DateTimeOffset.Now.AddMinutes(15);
        if (next < soonest) next = soonest;
        var file = Path.Combine(TasksDir, ".wake-up.xml");
        try
        {
            var user = System.Security.Principal.WindowsIdentity.GetCurrent().Name;
            File.WriteAllText(file, ScheduledTasks.WakeTaskXml(exe, next.LocalDateTime, user), System.Text.Encoding.Unicode);
            var (exit, output) = Schtasks("/Create", "/TN", ScheduledTasks.WakeTaskName(App.ProfileDir), "/XML", file, "/F");
            TaskLog(exit == 0 ? $"wake-up task set for {next.LocalDateTime:yyyy-MM-dd HH:mm}" : $"wake-up task not set: {output}");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            TaskLog($"wake-up task not set: {e.Message}");
        }
        finally
        {
            try { File.Delete(file); } catch (IOException) { } catch (UnauthorizedAccessException) { }
        }
    }

    /// <summary>Set when a new shell is started right away (a failed render thread): the quit leaves no wake-up task.</summary>
    bool noWakeTask;

    void StopTasks()
    {
        taskTimer?.Stop();
        taskReload?.Stop();
        taskWatcher?.Dispose();
        taskWatcher = null;
        if (Fixture is null && Writable)
            try
            {
                KeepPendingMessages();
            }
            catch (Exception e)
            {
                // The stop goes on (the held messages and the state are still saved).
                TaskLog($"keeping the queue for the next start failed: {e.GetType().Name}: {e.Message}");
            }
        LeaveWakeTask();
    }
}
