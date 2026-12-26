namespace Reframe.Shell.Core;

/// <summary>
/// The size a terminal gives its session: only a change of it is sent. While the terminal is fitted in steps (its font
/// set anew passes through sizes it does not keep) the steps are held and only the last one counts: a session told
/// 205 and then 207 columns redraws for both, and the redraw for 205 lands in a terminal that is 207 wide again.
/// </summary>
public sealed class FittedSize
{
    (uint Rows, uint Columns)? sent, step, early;
    bool held, known;

    /// <summary>The size to send now, or null: it is the one sent last, or it is a step (<see cref="Hold"/>).</summary>
    public (uint Rows, uint Columns)? Offer(uint rows, uint columns)
    {
        if (held)
        {
            step = (rows, columns);
            return null;
        }
        if (!known) early = (rows, columns);
        if (sent == (rows, columns)) return null;
        return sent = (rows, columns);
    }

    /// <summary>The size the session has, from its host: one sent before may never have reached it (#658).</summary>
    public void Known(uint rows, uint columns)
    {
        sent = (rows, columns);
        known = true;
    }

    /// <summary>
    /// Once, after the first <see cref="Known"/>: the size offered before the host could take one, when the session does
    /// not have it. A terminal that is not shown gets no other occasion to say it. <paramref name="fitted"/>: the
    /// terminal has just been fitted to its tile, and that size counts. One or two rows are a tile without its place yet.
    /// </summary>
    public (uint Rows, uint Columns)? Missed(bool fitted)
    {
        var size = early;
        early = null;
        if (fitted || size is not { Rows: > 2, Columns: > 2 } || size == sent) return null;
        return sent = size;
    }

    public void Hold()
    {
        held = true;
        step = null;
    }

    /// <summary>Drops the sizes <paramref name="change"/> passes through; steps already held stay held.</summary>
    public void Ignore(Action change)
    {
        var (heldBefore, stepBefore) = (held, step);
        held = true;
        try
        {
            change();
        }
        finally
        {
            (held, step) = (heldBefore, stepBefore);
        }
    }

    /// <summary>Ends <see cref="Hold"/>: the size to send, when the last step changed it. <paramref name="keep"/> false
    /// drops the steps (a terminal that is not shown does not size its session).</summary>
    public (uint Rows, uint Columns)? Release(bool keep)
    {
        held = false;
        var last = step;
        step = null;
        return keep && last is { } size ? Offer(size.Rows, size.Columns) : null;
    }
}
