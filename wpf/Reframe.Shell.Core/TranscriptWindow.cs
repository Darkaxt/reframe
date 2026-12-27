using System.Text;

namespace Reframe.Shell.Core;

/// <summary>A part of a transcript in whole lines, [First, End), read into a model.</summary>
public sealed record TranscriptWindow(TranscriptModel Model, long First, long End)
{
    /// <summary>The lines from the one that holds <paramref name="from"/> up to <paramref name="to"/>.</summary>
    public static TranscriptWindow Load(Stream stream, long from, long to)
    {
        // Where that line starts, also when it is a blank one, which gives nothing.
        var first = TranscriptReader.LineStart(stream, from);
        var lines = new List<string>();
        var end = TranscriptReader.Scan(stream, first, to, (_, line) => lines.Add(Encoding.UTF8.GetString(line)));
        var model = new TranscriptModel();
        model.Append(lines);
        return new(model, first, end);
    }

    /// <summary>The end of a transcript, from <paramref name="from"/> or from as far before it as it takes: bytes say nothing of what
    /// belongs together, so a part that shows no turn, or holds results of calls before it, starts earlier.</summary>
    /// <param name="whole">Also until the last turn is there from its message on.</param>
    /// <param name="step">How much earlier it tries first; each further try goes twice as far.</param>
    /// <param name="most">It goes no further back than this, as what it looks for may not be in the transcript at all: then the first
    /// part with a turn does, or one without any.</param>
    /// <param name="quick">Null when this much does not do, or would have to be read at once: more is not for the window's thread.</param>
    public static TranscriptWindow? LoadEnd(Stream stream, long from, long to, bool whole, long step, long most, bool quick = false)
    {
        TranscriptWindow? some = null;
        // Every try starts at an earlier line than the one before it, so it ends at the first one or at the most.
        for (; ; step *= 2)
        {
            if (quick)
            {
                var first = TranscriptReader.LineStart(stream, from, most);
                if (first < 0 || to - first > most) return null;
            }
            var window = Load(stream, from, to);
            if (window.First <= 0) return window;
            var turns = ChatTurns.Build(window.Model.Items);
            if (turns.Count > 0)
            {
                var joined = window.Model.ResultsAlone == 0;
                if (joined && (!whole || turns.Count > 1 || turns[0].Ask is not null)) return window;
                if (some is null || joined && some.Model.ResultsAlone > 0) some = window;
            }
            if (to - window.First >= most) return quick ? null : some ?? window;
            from = Math.Max(window.First - step, to - most);
        }
    }
}
