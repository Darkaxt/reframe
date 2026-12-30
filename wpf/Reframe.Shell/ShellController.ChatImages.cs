using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The images of a message from a chat view: into the session's prompt as images (<see cref="ImagePaste"/>), and kept while a
/// draft needs them.</summary>
sealed partial class ShellController
{
    /// <summary>The message as it is typed in when its images go as paths, before the text: Gemini's client takes no pasted image.</summary>
    static string? TypedWithPaths(SessionRecord record, string text, IReadOnlyList<string> images)
    {
        if (images.Count == 0 || record.Launch.Provider != "gemini") return null;
        foreach (var file in images) Drops.Touch(file);
        return (PasteText.FormatPaths(images, true) + text).Trim();
    }

    /// <summary>Puts the images in the session's empty prompt, or tells why not. They are looked at first: when one is no image,
    /// nothing is written at all.</summary>
    async Task<ImagePaste.Outcome> PutImagesAsync(string sessionId, HostView view, IReadOnlyList<string> images, PromptTyper typer, Func<int, Task<string?>> ready, Func<string?> check)
    {
        string Name(int n) => images.Count == 1 ? $"The image {Path.GetFileName(images[n])}" : $"Image {n + 1} ({Path.GetFileName(images[n])})";
        var refused = await Task.Run(() => images.Select(ImageFile.Refusal).ToList());
        if (refused.FindIndex(r => r is not null) is >= 0 and var bad) return new($"{Name(bad)} {refused[bad]}. Take it out or add it again, then send.");
        PasteText.Wsl? wsl = State.Sessions.GetValueOrDefault(sessionId) is { } record && WslPaths.Parse(record.Cwd) is { } place ? new(place.Distro, WslPaths.DefaultMountRoot) : null;
        var paste = new ImagePaste(typer, () => OutputOf(view),
            () => TakesNoMessage(sessionId) ?? (view.Connected ? check() : "The connection to the session broke while its images were added."), ready);
        return await paste.PutInAsync([.. images.Select((file, n) => (Name(n), PasteText.FormatPaths([file], true, wsl).TrimEnd()))]);
    }

    /// <summary>Ends a moment after the session wrote something, so that a burst is one, or after half a second without.</summary>
    static async Task OutputOf(HostView view)
    {
        var wrote = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        void Wrote(string _) => wrote.TrySetResult();
        view.Data += Wrote;
        try
        {
            await System.Threading.Tasks.Task.WhenAny(wrote.Task, System.Threading.Tasks.Task.Delay(500));
            await System.Threading.Tasks.Task.Delay(50);
        }
        finally
        {
            view.Data -= Wrote;
        }
    }

    DateTime nextDropsCleanup;

    /// <summary>After the start and once a day: the files Reframe saved for sessions go once they were not used for a while, but none that
    /// an unsent message needs (<see cref="DropsCleanup"/>). When it could not be done, again in an hour.</summary>
    async Task CleanDropsAsync()
    {
        if (DateTime.UtcNow < nextDropsCleanup || Fixture is not null || !Writable || Services is not { } services) return;
        nextDropsCleanup = DateTime.UtcNow.AddHours(1);
        try
        {
            // What is kept can need them.
            if (KeptPending) return;
            var unsent = new List<string>
            {
                Drafts.Everything(),
            };
            unsent.AddRange(Held.Select(m => m.Text));
            unsent.AddRange(pendingRuns.Values.Select(r => r.Text));
            unsent.AddRange(firstPrompts.Values.Select(p => p.Text ?? ""));
            unsent.AddRange(State.Sessions.Values.Where(s => s.Used != true).Select(s => s.Launch.InitialPrompt ?? ""));
            foreach (var id in State.Sessions.Keys.Where(Runs).ToList())
            {
                if (await ScreenOfAsync(id) is not var (data, rows))
                {
                    if (Runs(id)) return;
                    continue;
                }
                var gemini = IsGemini(id);
                if (DropsCleanup.ScreenDraftUnread(data, rows, gemini)) return;
                unsent.Add(data);
                if (PromptScreen.TextOf(data, rows) is { Length: > 0 } prompt) unsent.Add(prompt);
                var look = ClientScreen.Of(data, rows, gemini);
                if (look.Text.Length > 0) unsent.Add(look.Text);
            }
            if (await DropsCleanup.RunAsync(unsent, DraftsDir, services.CleanDropsAsync) is not { } removed) return;
            nextDropsCleanup = DateTime.UtcNow.AddDays(1);
            if (removed > 0) TaskLog($"dropped and pasted files: removed {removed} not used for {DropsCleanup.KeepFor.TotalDays:0} days");
        }
        catch (Exception e)
        {
            // A tick started it: nothing may escape into the dispatcher.
            TaskLog($"dropped and pasted files not cleaned up: {e.Message}");
        }
    }
}
