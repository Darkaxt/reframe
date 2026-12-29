using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What Reframe puts in a prompt, compared with what stands there. The clients wrap a text, blank its tabs, and show a long
/// paste as a mark of its own (seen in Claude Code 2.1.358 and Antigravity CLI 1.6.5): so blanks do not count, and such a mark counts
/// only with this text's own number of lines or characters.</summary>
/// <param name="Text">What is typed; empty for images alone.</param>
/// <param name="Images">How many images stand before it.</param>
public sealed partial record SentText(string Text, int Images = 0)
{
    const char Picture = '\uFFFC';

    [GeneratedRegex(@"\[Image\s*#\d+\]")] private static partial Regex ImageMark();
    // Claude Code: "[Pasted text #1 +3 lines]", without a count for one line. Gemini's client: "+4 lines" for the same text.
    [GeneratedRegex(@"^\[Pastedtext#\d+(?:\+(\d+)lines?)?\]$")] private static partial Regex PasteMark();
    // Gemini's client, for one long line. With its blanks, as only they part the two numbers.
    [GeneratedRegex(@"^\s*\[Pasted\s+text\s+#\d+\s+(\d+)\s*chars\]\s*$")] private static partial Regex LongLineMark();

    readonly string whole = new string(Picture, Images) + Key(Text);
    readonly int breaks = Text.Replace("\r\n", "\n").Count(c => c is '\n' or '\r');

    /// <summary>The characters of a text that a screen shows for certain: no blanks, no accents or invisible marks of their own, and one
    /// character for each image's mark.</summary>
    public static string Key(string text)
    {
        text = ImageMark().Replace(text, Picture.ToString());
        try
        {
            text = text.Normalize(NormalizationForm.FormD);
        }
        catch (ArgumentException)
        {
            // Half a character in it: compared as it is.
        }
        var key = new StringBuilder(text.Length);
        foreach (var c in text)
            if (!char.IsWhiteSpace(c) && char.GetUnicodeCategory(c) is not (UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.NonSpacingMark or UnicodeCategory.EnclosingMark))
                key.Append(c);
        return key.ToString();
    }

    /// <summary>Whether the prompt holds all of it and nothing else. Of a prompt cropped at its top, which its client says, the end is
    /// seen: the rest has to fit in the rows that are not. Images cannot be counted there.</summary>
    public bool StandsIn(ClientScreen.Look look)
    {
        var shown = Key(look.Text);
        if (look.At == Standing.Cropped)
            return Images == 0 && shown.Length > 0 && whole.EndsWith(shown, StringComparison.Ordinal) && whole.Length - shown.Length is > 0 and var hidden && hidden <= look.HiddenCells;
        return look.At == Standing.Prompt && whole.Length > 0 && (shown == whole || Collapsed(shown, look.Text));
    }

    /// <summary>Whether what stands in the prompt can only come from it: all of it, or its beginning, as clearing takes the end first.</summary>
    public bool Owns(ClientScreen.Look look)
    {
        if (look.At == Standing.Cropped) return StandsIn(look);
        var shown = Key(look.Text);
        return look.At == Standing.Prompt && shown.Length > 0 && (whole.StartsWith(shown, StringComparison.Ordinal) || Collapsed(shown, look.Text));
    }

    /// <summary>Whether a prompt that a client says it took is this one: pastes can be wrapped in tags of its own, and more can stand
    /// with it.</summary>
    public bool IsIn(string? submitted) => submitted is not null && whole.Length > Images && Key(PastedText.Plain(submitted)).Contains(Key(Text), StringComparison.Ordinal);

    bool Collapsed(string shown, string text)
    {
        if (Text.Length == 0) return false;
        if (Images == 0 && LongLineMark().Match(text) is { Success: true } line) return int.TryParse(line.Groups[1].Value, out var length) && Math.Abs(length - Text.Length) <= breaks + 2;
        if ( !shown.StartsWith(new string(Picture, Images), StringComparison.Ordinal) || PasteMark().Match(shown[Images..]) is not { Success: true } mark) return false;
        if (!mark.Groups[1].Success) return breaks == 0;
        return int.TryParse(mark.Groups[1].Value, out var lines) && lines - breaks is 0 or 1;
    }
}
