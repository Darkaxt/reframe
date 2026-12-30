using System.Windows;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A scheduled task of the thread, as the column at the right shows it. A wait (monitor) can be stopped, not run or paused.</summary>
/// <param name="Task">As it was read: what the user chooses is done to this one.</param>
/// <param name="Waiting">A run of it waits for the thread.</param>
sealed record ChatTask(ScheduledTask Task, string Schedule, string Next, bool Waiting)
{
    /// <summary>What it shows and which task it is: the column is drawn again when that changes.</summary>
    public string Look => $"{Task.Id}:{Task.UpdatedAt}:{Task.Name}:{Schedule}:{Next}:{Waiting}";
}

/// <summary>What a chat view knows of its thread and can ask of it. The thread's record may change under it (a model, a
/// name, for Gemini the conversation), so each is asked for when needed.</summary>
sealed class ChatThread
{
    public required string Id { get; init; }
    public required ChatDrafts Drafts { get; init; }
    public required Func<string> Conversation { get; init; }
    /// <summary>The folder it works in, where relative paths start.</summary>
    public Func<string?> Folder { get; init; } = () => null;
    public Func<string> Title { get; init; } = () => "Thread";
    public Func<string?> Provider { get; init; } = () => null;
    public Func<string> Status { get; init; } = () => "";
    public Func<string> Permission { get; init; } = () => "default";
    public Action<FrameworkElement> PermissionMenu { get; init; } = _ => { };
    public Func<IReadOnlyList<ChatTask>> Scheduled { get; init; } = () => [];
    /// <summary>Opens the thread's scheduled tasks at this one, below the element.</summary>
    public Action<string, FrameworkElement> OpenTask { get; init; } = (_, _) => { };
    public Action<ScheduledTask> RunTask { get; init; } = _ => { };
    /// <summary>Pauses the task, or resumes a paused one.</summary>
    public Action<ScheduledTask> PauseTask { get; init; } = _ => { };
    /// <summary>What the thread waits for, its waits, and the end of those that were shown.</summary>
    public Func<WaitDisplay?> Wait { get; init; } = () => null;
    public Func<IReadOnlyList<ScheduledTask>> Waits { get; init; } = () => [];
    public Action<IReadOnlyList<ScheduledTask>> StopWaits { get; init; } = _ => { };
    /// <summary>The GitHub stage it works on, as its record last saw the issue.</summary>
    public Func<ThreadStage?> Stage { get; init; } = () => null;
    /// <summary>The model and effort in use, and the ones it changes to while its client does not show them.</summary>
    public Func<ThreadModelChange.InWords> Model { get; init; } = () => new("default model");
    /// <summary>The model and effort of its record, as the menu ticks them.</summary>
    public Func<(string? Model, string? Effort)> Launch { get; init; } = () => (null, null);
    /// <summary>Gives it another model or effort; why not, when it cannot.</summary>
    public Func<string?, string?, string?> ChooseModel { get; init; } = (_, _) => null;
    /// <summary>Sends the text and its images; what becomes of it is told by the drafts. False when it is not even tried.</summary>
    public Func<string, IReadOnlyList<string>, bool> Send { get; init; } = (_, _) => false;
    public Action Interrupt { get; init; } = () => { };
    public Action ShowTerminal { get; init; } = () => { };
    public Action<string, bool> Fork { get; init; } = (_, _) => { };
    public Func<bool> WrapCode { get; init; } = () => true;
    public Func<ChatWidth> Width { get; init; } = () => ChatWidth.Comfortable;
    /// <summary>Descendant threads currently at work, in display order.</summary>
    public Func<IReadOnlyList<WorkingThread>> WorkingThreads { get; init; } = () => [];
    /// <summary>How many of the threads below it are paused.</summary>
    public Func<int> PausedBelow { get; init; } = () => 0;
    /// <summary>What is shown of its own pause.</summary>
    public Func<PauseDisplay?> Pause { get; init; } = () => null;
    /// <summary>Does for it what the top bar's Continue does. False when nothing can be sent now.</summary>
    public Func<bool> Continue { get; init; } = () => false;
    /// <summary>What this thread itself keeps running (shells, monitors, helper agents).</summary>
    public Func<IReadOnlyList<RunningWork>> RunningWork { get; init; } = () => [];
    /// <summary>Shows a thread as a click in the sidebar does (in this window or the one that already has it).</summary>
    public Action<string> ShowThread { get; init; } = _ => { };
    public Func<bool> ThreadsFolded { get; init; } = () => false;
    public Action<bool> SetThreadsFolded { get; init; } = _ => { };
    public Func<ProviderSignInState?> SignInState { get; init; } = () => null;
    public Action SignInAct { get; init; } = () => { };

    public bool Gemini => Provider() == "gemini";
}
