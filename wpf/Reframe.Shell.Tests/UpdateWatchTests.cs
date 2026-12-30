using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class UpdateWatchTests
{
    const string Json = """{"version":"0.11.0-claudegpt.85","executable":"D:\\Tools\\Reframe\\releases\\0.11.0-claudegpt.85\\reframe.exe","status":"installed_pending_launch"}""";

    [Fact]
    public void A_different_installed_version_is_pending()
    {
        var update = UpdateWatch.Pending(Json, "0.11.0-claudegpt.84+abc", _ => true);
        Assert.Equal("0.11.0-claudegpt.85", update?.Version);
    }

    [Fact]
    public void The_running_version_is_not_pending_even_with_a_commit_suffix()
        => Assert.Null(UpdateWatch.Pending(Json, "0.11.0-claudegpt.85+1234", _ => true));

    [Fact]
    public void A_missing_executable_or_half_written_file_is_not_pending()
    {
        Assert.Null(UpdateWatch.Pending(Json, "0.11.0-claudegpt.84", _ => false));
        Assert.Null(UpdateWatch.Pending("{\"version\":", "0.11.0-claudegpt.84", _ => true));
    }

    [Fact]
    public void The_active_file_sits_beside_the_releases_folder()
    {
        Assert.Equal(Path.Combine(@"D:\Tools\Reframe", "active.json"), UpdateWatch.ActiveFile(@"D:\Tools\Reframe\releases\0.11.0-claudegpt.84\"));
        Assert.Equal(Path.Combine(@"D:\Tools\Reframe", "active.json"), UpdateWatch.ActiveFile(@"D:\Tools\Reframe\releases\0.11.0.265\"));
        Assert.Null(UpdateWatch.ActiveFile(@"D:\src\bin\Debug\"));
    }

    [Fact]
    public void Old_and_new_version_forms_both_trigger_pending_updates()
    {
        const string newJson = """{"version":"0.11.0.265","executable":"D:\\Tools\\Reframe\\releases\\0.11.0.265\\reframe.exe","status":"installed_pending_launch"}""";
        const string oldJson = """{"version":"0.11.0-claudegpt.264","executable":"D:\\Tools\\Reframe\\releases\\0.11.0-claudegpt.264\\reframe.exe","status":"installed_pending_launch"}""";

        // Old installed release sees new four-number release as pending.
        Assert.Equal("0.11.0.265", UpdateWatch.Pending(newJson, "0.11.0-claudegpt.264", _ => true)?.Version);
        // New release rolling back to old form sees it as pending.
        Assert.Equal("0.11.0-claudegpt.264", UpdateWatch.Pending(oldJson, "0.11.0.265", _ => true)?.Version);
        // Same new-form version (even with commit suffix) is not pending.
        Assert.Null(UpdateWatch.Pending(newJson, "0.11.0.265+abc", _ => true));
    }
}
