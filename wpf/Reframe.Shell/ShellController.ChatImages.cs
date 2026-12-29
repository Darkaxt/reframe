using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The images of a message from a chat view: into the session's prompt as images (<see cref="ImagePaste"/>), and kept while a
/// draft needs them.</summary>
sealed partial class ShellController
{
    /// <summary>The message as it is typed in when its images go as paths, before the text: Gemini's client takes no pasted image.</summary>
    static string? TypedWithPaths(SessionRecord record, string text, IReadOnlyList<string> images) =>
        images.Count > 0 && record.Launch.Provider == "gemini" ? (PasteText.FormatPaths(images, true) + text).Trim() : null;

    /// <summary>Puts the images in the session's empty prompt, or tells why not. They are looked at first: when one is no image,
    /// nothing is written at all.</summary>
    async Task<ImagePaste.Outcome> PutImagesAsync(string sessionId, HostView view, IReadOnlyList<string> images)
    {
        string Name(int n) => images.Count == 1 ? $"The image {Path.GetFileName(images[n])}" : $"Image {n + 1} ({Path.GetFileName(images[n])})";
        var refused = await Task.Run(() => images.Select(ImageFile.Refusal).ToList());
        if (refused.FindIndex(r => r is not null) is >= 0 and var bad) return new($"{Name(bad)} {refused[bad]}. Take it out or add it again, then send.");
        PasteText.Wsl? wsl = State.Sessions.GetValueOrDefault(sessionId) is { } record && WslPaths.Parse(record.Cwd) is { } place ? new(place.Distro, WslPaths.DefaultMountRoot) : null;
        var paste = new ImagePaste(view.InputAsync, () => ScreenOfAsync(sessionId), () => OutputOf(view),
            () => TakesNoMessage(sessionId) ?? (view.Connected ? null : "The connection to the session broke while its images were added."));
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

    DateTime picturesKept;

    /// <summary>Once a day: the pictures that unsent messages need count as used, so that no clean-up by age takes them.</summary>
    void KeepPictures()
    {
        if (DateTime.UtcNow - picturesKept < TimeSpan.FromDays(1)) return;
        picturesKept = DateTime.UtcNow;
        var files = Drafts.Images;
        if (files.Count > 0) _ = System.Threading.Tasks.Task.Run(() => Drops.Keep(files, DateTime.UtcNow));
    }
}
