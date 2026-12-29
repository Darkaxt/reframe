namespace Reframe.Shell.Core;

/// <summary>
/// Reads Claude Code's prompt off a thread's screen (the host's snapshot): the line that starts with its marker and
/// stands alone between the lowest rule and one above it. Used where <see cref="InputGuard"/>, which follows the user's keys only, may be
/// wrong: Up then Down leaves the prompt empty, and a digit that answers a hint is not written in it.
/// </summary>
public static class PromptScreen
{
    /// <summary>Whether the prompt is seen to hold nothing (blank, or only its dim placeholder or suggestion); false when it holds text or text is stashed,
    /// or when the screen shows no such prompt (several lines written, a dialog, another client): never a guess.</summary>
    public static bool IsEmpty(string snapshot, int rows)
    {
        var lines = snapshot.Split("\r\n");
        // The lowest rule closes the prompt in use. Nothing above it is looked at instead: an older frame may still be there.
        var rule = lines.Length - 1;
        while (rule >= 0 && !IsRule(lines[rule])) rule--;
        if (rule < 2 || rule < lines.Length - rows || !IsRule(lines[rule - 2])) return false;
        // Text put away with Ctrl+S ("draft stashed" over the prompt): the client puts it back after the next prompt that is sent.
        if (rule > 2 && string.Concat(Cells(lines[rule - 3]).Select(c => c.Char)).Contains("draft stashed")) return false;
        var cells = Cells(lines[rule - 1]);
        if (cells.Count == 0 || cells[0].Char is not ('❯' or '>') || cells.Count > 1 && !char.IsWhiteSpace(cells[1].Char)) return false;
        var written = cells.Skip(1).Where(c => !char.IsWhiteSpace(c.Char)).ToList();
        // The placeholder: its first character is under the cursor (inverse), the rest dim. What is typed is not dim.
        return written.Count == 0 || written.Count > 1 && written[0] is { Inverse: true } or { Dim: true } && written.Skip(1).All(c => c.Dim);
    }

    /// <summary>What stands in the prompt, its lines put together without the mark before it: a dim suggestion too. Null when the
    /// screen shows no prompt. Also above a menu that takes the keys: for what is typed, <see cref="ClientScreen"/> decides.</summary>
    public static string? TextOf(string snapshot, int rows)
    {
        var lines = snapshot.Split("\r\n");
        var rule = lines.Length - 1;
        while (rule >= 0 && !IsRule(lines[rule])) rule--;
        var top = rule - 1;
        while (top >= 0 && !IsRule(lines[top])) top--;
        if (top < 0 || top < lines.Length - rows - 1 || top == rule - 1) return null;
        var text = new System.Text.StringBuilder();
        for (var n = top + 1; n < rule; n++)
        {
            var cells = Cells(lines[n]);
            if (n == top + 1 && (cells.Count == 0 || cells[0].Char is not ('❯' or '>'))) return null;
            text.Append(string.Concat(cells.Skip(2).Select(c => c.Char)).TrimEnd());
        }
        return text.ToString();
    }

    /// <summary>A rule over or under the prompt; the thread's name or a note may stand in it.</summary>
    internal static bool IsRule(string line)
    {
        var cells = Cells(line);
        return cells.Count > 0 && cells[0].Char == '─' && cells.Count(c => c.Char == '─') >= 10;
    }

    /// <param name="Grey">In the terminal's bright black, as Gemini's client writes a hint in its empty prompt.</param>
    internal readonly record struct Cell(char Char, bool Dim, bool Inverse, bool Grey = false);

    /// <summary>A snapshot line's characters with the attributes that matter here; cells skipped over count as blanks.</summary>
    internal static List<Cell> Cells(string line)
    {
        var cells = new List<Cell>();
        bool dim = false, inverse = false, grey = false;
        for (var i = 0; i < line.Length; i++)
        {
            if (line[i] != '\u001b')
            {
                cells.Add(new Cell(line[i], dim, inverse, grey));
                continue;
            }
            if (i + 1 >= line.Length || line[i + 1] != '[')
            {
                // A code without parameters, such as ESC > (the keypad's mode, at each snapshot's end): its character is not text.
                while (i + 1 < line.Length && line[i + 1] is >= ' ' and <= '/') i++;
                if (i + 1 < line.Length && line[i + 1] != '\u001b') i++;
                continue;
            }
            var end = i + 2;
            while (end < line.Length && line[end] is < '@' or > '~') end++;
            if (end >= line.Length) break;
            var codes = line[(i + 2)..end].Split(';');
            if (line[end] == 'C') cells.AddRange(Enumerable.Repeat(new Cell(' ', false, false), Math.Clamp(int.TryParse(codes[0], out var skipped) ? skipped : 1, 1, 1000)));
            else if (line[end] == 'm')
                for (var c = 0; c < codes.Length; c++)
                    switch (codes[c])
                    {
                        case "" or "0": dim = inverse = grey = false; break;
                        case "2": dim = true; break;
                        case "22": dim = false; break;
                        case "7": inverse = true; break;
                        case "27": inverse = false; break;
                        // A colour: 38;5;n or 38;2;r;g;b.
                        case "38" or "48":
                            grey &= codes[c] == "48";
                            c += codes.ElementAtOrDefault(c + 1) == "5" ? 2 : 4;
                            break;
                        case ['3', >= '0' and <= '9'] or ['9', >= '0' and <= '7']: grey = codes[c] == "90"; break;
                    }
            i = end;
        }
        return cells;
    }
}
