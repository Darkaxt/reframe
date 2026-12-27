using System.Diagnostics;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using Xunit;
using Xunit.Abstractions;

namespace Reframe.Shell.Tests;

/// <summary>What a new row costs the UI thread in a long running turn (R4.7: under 16 ms; it was 1240 ms before the rows were
/// kept).</summary>
[Collection("theme")]
public class ChatTimingTests(ITestOutputHelper output)
{
    const double Most = 16;

    /// <summary>Prose and commands in turn: 400 rows of their own.</summary>
    static void Mixed(SyntheticTranscript file, int n)
    {
        if (n % 2 == 0)
            file.Says("a" + n, $"Step {n}: the **parser** keeps `Token{n}` as it is.\n\n- one point about it\n- another, longer point that wraps in a narrow tile when there is little room for it");
        else file.Runs("call" + n, $"dotnet test --filter Name~Case{n}", $"Runs case {n}");
    }

    /// <summary>One group of 400 calls, opened.</summary>
    static void Calls(SyntheticTranscript file, int n) => file.Runs("call" + n, $"dotnet test --filter Name~Case{n}", $"Runs case {n}");

    void Measure(Action<SyntheticTranscript, int> add, bool open)
    {
        using var file = new SyntheticTranscript().You("u", "Run every case.");
        for (var n = 1; n <= 400; n++) add(file, n);
        var times = new List<double>();
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File);
            using (window)
            {
                if (open)
                {
                    WpfThread.All<Button>(view).First(b => AutomationProperties.GetName(b).Contains("400")).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                    view.UpdateLayout();
                    Assert.True(WpfThread.All<Button>(view).Count() > 400, "the group is not open");
                }
                for (var n = 401; n <= 440; n++)
                {
                    add(file, n);
                    var watch = Stopwatch.StartNew();
                    view.Refresh(false);
                    view.UpdateLayout();
                    times.Add(watch.Elapsed.TotalMilliseconds);
                }
            }
        });
        times.Sort();
        var said = $"a new row took {times[times.Count / 2]:0.0} ms (median; best {times[0]:0.0}, worst {times[^1]:0.0})";
        output.WriteLine(said);
        if (Environment.GetEnvironmentVariable("REFRAME_PICTURES") is { Length: > 0 } folder)
            File.AppendAllText(Path.Combine(Directory.CreateDirectory(folder).FullName, "timing.txt"), $"{(open ? "open group of 400 calls" : "400 steps")}: {said}\n");
        Assert.True(times[times.Count / 2] < Most, said);
    }

    [Fact]
    public void A_new_row_in_a_turn_of_400_steps_is_cheap() => Measure(Mixed, false);

    [Fact]
    public void A_new_call_in_an_open_group_of_400_is_cheap() => Measure(Calls, true);
}
