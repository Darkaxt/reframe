using System.Runtime.InteropServices;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class UiFaultsTests
{
    [Fact]
    public void Outlives_composition_going_off_during_a_driver_reset_only()
    {
        Assert.True(UiFaults.Survivable(new COMException("Desktop composition is disabled", UiFaults.CompositionDisabled)));
        Assert.False(UiFaults.Survivable(new COMException("other", unchecked((int)0x80004005))));
        Assert.False(UiFaults.Survivable(new InvalidOperationException("x")));
    }

    [Fact]
    public void Tells_a_failed_render_thread_apart_to_restart_the_shell()
    {
        var failed = new COMException("UCEERR_RENDERTHREADFAILURE (0x88980406)", UiFaults.RenderThreadFailure);
        Assert.True(UiFaults.RenderThreadFailed(failed));
        // Not outlived in place: the windows could never paint again.
        Assert.False(UiFaults.Survivable(failed));
        Assert.False(UiFaults.RenderThreadFailed(new COMException("Desktop composition is disabled", UiFaults.CompositionDisabled)));
        Assert.False(UiFaults.RenderThreadFailed(new InvalidOperationException("x")));
    }

    [Fact]
    public void Describes_type_hresult_and_stack_on_one_line()
    {
        Exception error;
        try
        {
            throw new COMException("composition\r\nis off", UiFaults.CompositionDisabled);
        }
        catch (COMException e)
        {
            error = e;
        }
        var line = UiFaults.Describe(error);
        Assert.StartsWith("System.Runtime.InteropServices.COMException (0x80263001): composition is off | ", line);
        Assert.DoesNotContain('\n', line);
    }
}
