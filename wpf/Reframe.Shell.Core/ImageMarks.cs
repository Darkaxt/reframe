using System.Text;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>The marks Claude Code writes in a message for its images: <c>[Image #3]</c>, numbered through the whole session.</summary>
public static partial class ImageMarks
{
    // A line of the prompt can end inside a mark.
    [GeneratedRegex(@"\[Image\s*#\d+\]")] private static partial Regex Mark();
    [GeneratedRegex(@"\G\s*\[Image #\d+\]")] private static partial Regex Next();

    /// <summary>What comes after the marks a message begins with, when there are exactly so many; else null.</summary>
    public static string? After(string text, int images)
    {
        var (at, count) = (0, 0);
        while (Next().Match(text, at) is { Success: true } mark) (at, count) = (at + mark.Length, count + 1);
        return count == images ? text[at..].TrimStart() : null;
    }

    /// <summary>How many marks a text holds, and whether it holds anything else.</summary>
    public static (int Count, bool Other) In(string text) => (Mark().Count(text), Mark().Replace(text, "").Trim().Length > 0);

    /// <summary>The words of a message whose images are shown with it: without the marks before them and on lines of their own. One
    /// inside a sentence names its image by its place in this message, as the session's number means nothing beside it.</summary>
    /// <param name="text">As the transcript is read: with "[image]" on a line in the place of each picture.</param>
    public static string Words(string text, int images)
    {
        if (images <= 0) return text.Trim();
        var lines = text.Split('\n');
        var drop = images;
        for (var i = lines.Length - 1; i >= 0 && drop > 0; i--)
        {
            if (lines[i].Trim() != "[image]") continue;
            lines[i] = null!;
            drop--;
        }
        return StripMarks(string.Join('\n', lines.Where(l => l is not null)), images);
    }

    /// <summary>Strips only <c>[Image #N]</c> marks from text that already excludes synthetic picture blocks (<see cref="UserMessageItem.UserText"/>),
    /// so literal <c>[image]</c> lines written by the user are never removed (#945).</summary>
    public static string StripMarks(string text, int images)
    {
        if (images <= 0) return text.Trim();
        var (words, at, n) = (new StringBuilder(), 0, 0);
        foreach (Match mark in Mark().Matches(text))
        {
            words.Append(text, at, mark.Index - at);
            at = mark.Index + mark.Length;
            n++;
            var line = words.ToString();
            var alone = line[(line.LastIndexOf('\n') + 1)..].Trim().Length == 0 && (text.IndexOf('\n', at) is >= 0 and var end ? text[at..end] : text[at..]).Trim().Length == 0;
            if (n <= images && (alone || string.IsNullOrWhiteSpace(line))) continue;
            words.Append(n <= images ? $"image {n}" : mark.Value);
        }
        return words.Append(text, at, text.Length - at).ToString().Trim();
    }
}
