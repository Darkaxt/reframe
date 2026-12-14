namespace Reframe.Shell.Core;

/// <summary>Exceptions on the UI thread the shell outlives instead of ending with them.</summary>
public static class UiFaults
{
    /// <summary>DWM_E_COMPOSITIONDISABLED: desktop composition went off for a moment, as it does while the graphics driver
    /// resets (a TDR). WPF's WindowChrome answers the composition change by extending the glass frame, which then throws;
    /// it runs again when composition is back, so skipping the one call loses nothing.</summary>
    public const int CompositionDisabled = unchecked((int)0x80263001);

    /// <summary>Whether the UI thread may carry on past <paramref name="error"/>.</summary>
    public static bool Survivable(Exception error) =>
        error is System.Runtime.InteropServices.COMException { HResult: CompositionDisabled };

    /// <summary>The log line for an exception that reached the top of a thread: type, HRESULT and the first stack lines.</summary>
    public static string Describe(Exception error, int stackLines = 12)
    {
        var stack = (error.StackTrace ?? "").Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
        return $"{error.GetType().FullName} (0x{error.HResult:x8}): {error.Message.ReplaceLineEndings(" ")}"
            + (stack.Length == 0 ? "" : " | " + string.Join(" <- ", stack.Take(stackLines)))
            + (error.InnerException is { } inner ? $" || inner {inner.GetType().FullName}: {inner.Message.ReplaceLineEndings(" ")}" : "");
    }
}
