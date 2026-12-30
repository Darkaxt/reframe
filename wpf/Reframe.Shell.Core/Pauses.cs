using System.Globalization;

namespace Reframe.Shell.Core;

public enum PauseState { Pausing, Paused, Continuing, Resumed }

/// <summary>What is shown of a thread's pause.</summary>
/// <param name="Icon">Its status icon is pause bars in a circle: it neither works nor asks something, nor could it not start.</param>
public sealed record PauseDisplay(PauseState State, string Text, bool Icon)
{
    /// <summary>The text with its sign: a state is never told by colour alone.</summary>
    public string Line => State switch { PauseState.Pausing or PauseState.Paused => "\u23F8 ", PauseState.Continuing => "\u25B7 ", _ => "\u25B6 " } + Text;
}

/// <summary>What the top bar says of all threads; <paramref name="Short"/> where the whole text has no room.</summary>
/// <param name="Held">Its part about the paused threads, or null.</param>
/// <param name="Continued">Its part about those Continue was pressed for, or null.</param>
public sealed record PauseSummary(string Text, string Short, string Tooltip, string? Held, string? Continued);

/// <summary>Which threads are paused, continuing and resumed (docs/pause-display-spec.md), from what is recorded of them.</summary>
public static class Pauses
{
    /// <summary>How long "Resumed" is shown.</summary>
    public static readonly TimeSpan ResumedFor = TimeSpan.FromMinutes(2);

    /// <param name="status">The thread's own status ("scheduled" is only shown, <c>StatusOf</c> never says it).</param>
    /// <param name="continueWaits">Its Continue waits to be typed in.</param>
    /// <param name="resumedAt">When its Continue was typed in.</param>
    public static PauseDisplay? Of(string status, double? pausedAt, bool continueWaits, DateTimeOffset? resumedAt, DateTimeOffset now)
    {
        var works = status is "busy" or "starting" or "background";
        var icon = !works && status is not ("waiting" or "error");
        if (pausedAt is { } paused)
        {
            var at = At(DateTimeOffset.FromUnixTimeMilliseconds((long)paused), now);
            return continueWaits ? new(PauseState.Continuing, "Continuing, waits for its turn", icon)
                : works ? new(PauseState.Pausing, $"Pausing, asked at {at}", false)
                : new(PauseState.Paused, $"Paused since {at}", icon);
        }
        return resumedAt is { } resumed && now - resumed < ResumedFor ? new(PauseState.Resumed, $"Resumed at {At(resumed, now)}", false) : null;
    }

    /// <summary>The time, with the day when it was not today.</summary>
    static string At(DateTimeOffset time, DateTimeOffset now) =>
        time.LocalDateTime.ToString(time.LocalDateTime.Date == now.LocalDateTime.Date ? "HH:mm" : "d MMM HH:mm", CultureInfo.InvariantCulture);

    /// <summary>The top bar's counts, or null when there is nothing to say.</summary>
    /// <param name="paused">The paused threads: pausing, paused or continuing.</param>
    /// <param name="continued">The names of those the last Continue has let go on.</param>
    public static PauseSummary? Summary(IReadOnlyCollection<(string Name, PauseState State)> paused, IReadOnlyCollection<string> continued)
    {
        List<string> Names(PauseState state) => [.. paused.Where(t => t.State == state).Select(t => t.Name)];
        var (stopped, working, continuing) = (Names(PauseState.Paused), Names(PauseState.Pausing), Names(PauseState.Continuing));
        var (held, all) = (stopped.Count + working.Count, continuing.Count + continued.Count);
        List<string> brief = [], names = [];
        string? heldText = null, continuedText = null;
        if (held > 0)
        {
            heldText = $"{held} paused" + (working.Count > 0 ? $" · {working.Count} still at work" : "");
            brief.Add($"\u23F8 {held}");
        }
        if (all > 0)
        {
            continuedText = continuing.Count > 0 ? $"{continued.Count} of {all} continued" : $"{all} continued";
            brief.Add(continuing.Count > 0 ? $"\u25B7 {continued.Count}/{all}" : $"\u25B6 {all}");
        }
        if (brief.Count == 0) return null;
        void Tell(string state, IReadOnlyCollection<string> of)
        {
            if (of.Count > 0) names.Add($"{state}: {string.Join(", ", of.Order(StringComparer.OrdinalIgnoreCase))}");
        }
        Tell("Paused", stopped);
        Tell("Asked to pause, still at work", working);
        Tell("Continue waits for its turn", continuing);
        Tell("Continued", continued);
        var whole = string.Join(" · ", new[] { heldText, continuedText }.OfType<string>());
        return new(whole, string.Join(" ", brief), whole + "\n\n" + string.Join("\n", names), heldText, continuedText);
    }

    /// <summary>When it was paused, as threads.json tells it.</summary>
    public static string? Iso(double? pausedAt) =>
        pausedAt is { } at ? DateTimeOffset.FromUnixTimeMilliseconds((long)at).ToLocalTime().ToString("yyyy-MM-ddTHH:mm:sszzz", CultureInfo.InvariantCulture) : null;
}
