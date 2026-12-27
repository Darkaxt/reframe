using System.Text;

namespace Reframe.Shell.Core;

/// <summary>A part of a transcript in whole lines, [First, End), read into a model.</summary>
public sealed record TranscriptWindow(TranscriptModel Model, long First, long End)
{
    /// <summary>The lines from the one that holds <paramref name="from"/> up to <paramref name="to"/>.</summary>
    public static TranscriptWindow Load(Stream stream, long from, long to)
    {
        var lines = new List<string>();
        var first = -1L;
        var end = TranscriptReader.Scan(stream, TranscriptReader.LineStart(stream, from), to, (at, line) =>
        {
            if (first < 0) first = at;
            lines.Add(Encoding.UTF8.GetString(line));
        });
        var model = new TranscriptModel();
        model.Append(lines);
        return new(model, first < 0 ? end : first, end);
    }

    /// <summary>The end of a transcript, from <paramref name="from"/> or from as far before it as it takes: bytes say nothing of what
    /// belongs together, so a part that shows no turn, or holds results of calls before it, starts earlier.</summary>
    /// <param name="whole">Also until the last turn is there from its message on.</param>
    /// <param name="step">How much earlier it tries first; each further try goes twice as far.</param>
    /// <param name="most">Not more than this for a call or a message that may not be in the transcript at all: then the first part with
    /// a turn does.</param>
    /// <param name="quick">Null when this much does not do, or a line is longer: more is not for the window's thread.</param>
    public static TranscriptWindow? LoadEnd(Stream stream, long from, long to, bool whole, long step, long most, bool quick = false)
    {
        TranscriptWindow? some = null;
        for (; ; step *= 2)
        {
            if (quick && TranscriptReader.LineStart(stream, from, most) < 0) return null;
            var window = Load(stream, from, to);
            if (window.First <= 0) return window;
            var turns = ChatTurns.Build(window.Model.Items);
            if (turns.Count > 0)
            {
                var joined = window.Model.ResultsAlone == 0;
                if (joined && (!whole || turns.Count > 1 || turns[0].Ask is not null)) return window;
                if (some is null || joined && some.Model.ResultsAlone > 0) some = window;
            }
            if (to - window.First >= most)
            {
                if (quick) return null;
                if (some is not null) return some;
            }
            from = window.First - step;
            if (some is not null) from = Math.Max(from, to - most);
        }
    }
}
