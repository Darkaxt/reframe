using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Runs a test of a control on the one thread that owns them here, with the shell's theme loaded. Its classes belong to
/// the collection "theme": there is one Application per process.</summary>
static class WpfThread
{
    static readonly Lazy<Dispatcher> Ui = new(() =>
    {
        var ready = new TaskCompletionSource<Dispatcher>();
        var thread = new Thread(() =>
        {
            SynchronizationContext.SetSynchronizationContext(new DispatcherSynchronizationContext());
            ready.SetResult(Dispatcher.CurrentDispatcher);
            Dispatcher.Run();
        }) { IsBackground = true };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        return ready.Task.Result;
    });

    public static void Run(Action test) => Ui.Value.Invoke(() =>
    {
        if (Application.Current is null)
        {
            var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
            foreach (var part in new[] { "Tokens", "Controls", "Forms" })
                app.Resources.MergedDictionaries.Add(new ResourceDictionary { Source = new Uri($"pack://application:,,,/Reframe.Shell;component/Theme/{part}.xaml") });
        }
        test();
    });

    /// <summary>Lets the thread do its work until something holds, at most ten seconds.</summary>
    public static void Until(Func<bool> holds)
    {
        var last = DateTime.UtcNow.AddSeconds(10);
        while (!holds() && DateTime.UtcNow < last) Yield();
        Assert.True(holds(), "it did not come to hold in ten seconds");
    }

    /// <summary>Lets the thread do the work that waits for it.</summary>
    public static void Yield()
    {
        var frame = new DispatcherFrame();
        var timer = new DispatcherTimer(TimeSpan.FromMilliseconds(20), DispatcherPriority.ApplicationIdle, (_, _) => frame.Continue = false, Dispatcher.CurrentDispatcher);
        Dispatcher.PushFrame(frame);
        timer.Stop();
    }

    public static ChatDrafts Drafts() => new(Path.Combine(Path.GetTempPath(), "reframe-no-drafts"), write: (_, _) => { });

    /// <summary>The chat view on a synthetic transcript, laid out in a window that is never shown.</summary>
    public static (ChatView View, HwndSource Window) Chat(string transcript, string status = "busy", int width = 900, int height = 900, ChatThread? thread = null)
    {
        var view = new ChatView(thread ?? new ChatThread
        {
            Id = "thread", Drafts = Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Status = () => status, Title = () => "Synthetic",
            Model = () => new("Opus 5.6 · medium"),
        }) { Transcript = transcript };
        var window = new HwndSource(new HwndSourceParameters("chat test", width, height) { WindowStyle = unchecked((int)0x80000000) /* a popup: no frame, any size */ }) { RootVisual = view };
        view.Refresh(true);
        view.UpdateLayout();
        return (view, window);
    }

    public static IEnumerable<T> All<T>(DependencyObject from) where T : DependencyObject
    {
        for (var n = 0; n < VisualTreeHelper.GetChildrenCount(from); n++)
        {
            var child = VisualTreeHelper.GetChild(from, n);
            if (child is T found) yield return found;
            foreach (var deeper in All<T>(child)) yield return deeper;
        }
    }
}

/// <summary>A transcript in a file of its own, line by line as Claude Code writes them.</summary>
sealed class SyntheticTranscript : IDisposable
{
    int count;
    public string File { get; } = Path.Combine(Path.GetTempPath(), $"reframe-chat-{Guid.NewGuid():N}.jsonl");

    static string Json(object o) => System.Text.Json.JsonSerializer.Serialize(o);
    string At() => new DateTime(2026, 12, 1, 8, 0, 0, DateTimeKind.Utc).AddSeconds(3 * count++).ToString("o");

    public SyntheticTranscript Add(params string[] lines)
    {
        System.IO.File.AppendAllLines(File, lines);
        return this;
    }

    public SyntheticTranscript You(string uuid, string text, string? at = null) => Add(Json(new { type = "user", uuid, timestamp = at ?? At(), message = new { role = "user", content = text } }));
    /// <summary>A message with a picture of so many characters of data.</summary>
    public SyntheticTranscript Shows(string uuid, string text, int size) => Shows(uuid, text, new { type = "image", source = new { type = "base64", media_type = "image/png", data = "iVBOR" + new string('A', size) } });
    public SyntheticTranscript Shows(string uuid, string text, object picture) =>
        Add(Json(new { type = "user", uuid, timestamp = At(), message = new { role = "user", content = text.Length > 0 ? new[] { new { type = "text", text }, picture } : [picture] } }));
    public SyntheticTranscript Says(string uuid, string text) => Add(Said(uuid, new { type = "text", text }));
    public SyntheticTranscript Thinks(string uuid, string thinking) => Add(Said(uuid, new { type = "thinking", thinking }));
    public SyntheticTranscript Runs(string id, string command, string why) => Calls(id, "Bash", new { command, description = why });
    public SyntheticTranscript Calls(string id, string name, object input) => Add(Said("c" + id, new { type = "tool_use", id, name, input }));
    public SyntheticTranscript Ends(string id, string text, bool error = false) =>
        Add(Json(new { type = "user", uuid = "r" + id, timestamp = At(), message = new { role = "user", content = new[] { new { type = "tool_result", tool_use_id = id, is_error = error, content = text } } } }));
    public SyntheticTranscript WhileItWorked(string uuid, string prompt, string at) =>
        Add(Json(new { type = "attachment", uuid, timestamp = at, attachment = new { type = "queued_command", prompt, commandMode = "prompt" } }));

    string Said(string uuid, object block) => Json(new { type = "assistant", uuid, timestamp = At(), message = new { id = "m" + uuid, role = "assistant", content = new[] { block } } });

    public void Dispose() => System.IO.File.Delete(File);
}
