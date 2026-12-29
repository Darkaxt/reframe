using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class SalesPageTests
{
    static MonitorWarning? Of(string? url, string? page) =>
        MonitorWarning.OfPage("s1", "Nightly", new JsonObject { ["url"] = url, ["page"] = page }, 5);

    [Fact]
    public void Its_warning_names_the_thread_and_page_and_keeps_the_address_for_the_click()
    {
        var warning = Of("https://antigravity.google/g1-credits?email=sam%40example.com", "antigravity.google/g1-credits")!;
        Assert.Equal(("Page not opened", "Nightly", false), (warning.Title, warning.Name, warning.OfProcess));
        Assert.Equal("antigravity.google/g1-credits", warning.CommandLine);
        Assert.Equal("https://antigravity.google/g1-credits?email=sam%40example.com", warning.Page);
        // The account is shown nowhere.
        Assert.DoesNotContain("sam", warning.Message + warning.CommandLine + warning.Id + warning.Title);
        // The same page again, asked for with another query, is the same notice; another thread's or page is not.
        Assert.Equal(warning.Id, Of("https://antigravity.google/g1-credits?utm=2", "antigravity.google/g1-credits")!.Id);
        Assert.NotEqual(warning.Id, Of("https://one.google.com/ai", "one.google.com/ai")!.Id);
        // A click on the toast finds it again.
        Assert.Equal(warning.Id, Notifications.SessionFromActivation("reframe-session=" + Uri.EscapeDataString(warning.Id)));
    }

    static MonitorWarning Asked(string thread, string page) =>
        MonitorWarning.OfPage(thread, "Nightly", new JsonObject { ["url"] = $"https://{page}?from=cli", ["page"] = page }, 5)!;

    /// <summary>What is remembered hangs on nothing but the thread's process: not on the warnings shown, dismissed or kept.</summary>
    [Fact]
    public void A_page_is_told_once_while_the_threads_process_runs()
    {
        var told = new ToldPages();
        var first = Asked("s1", "claude.ai/upgrade");
        Assert.True(told.Add(first));
        for (var i = 0; i < 60; i++) Assert.True(told.Add(Asked($"other {i}", "claude.ai/upgrade")));
        Assert.False(told.Add(Asked("s1", "claude.ai/upgrade")));
        Assert.True(told.Add(Asked("s1", "claude.ai/pricing")));
        // An outstanding notice still opens its page.
        Assert.Same(first, told.Find(first.Id));

        told.Forget("s1");
        Assert.Null(told.Find(first.Id));
        Assert.False(told.Add(Asked("other 1", "claude.ai/upgrade")));
        Assert.True(told.Add(Asked("s1", "claude.ai/upgrade")));
    }

    [Fact]
    public void A_client_that_asks_for_ever_new_pages_repeats_none_and_fills_nothing()
    {
        var told = new ToldPages();
        Assert.Equal(ToldPages.PerThread, Enumerable.Range(0, 1000).Count(i => told.Add(Asked("s1", $"claude.ai/upgrade/{i}"))));
        Assert.False(told.Add(Asked("s1", "claude.ai/upgrade/0")));
        Assert.True(told.Add(Asked("s2", "claude.ai/upgrade/0")));
    }

    [Theory]
    [InlineData("file:///C:/Windows/notepad.exe", "x")]
    [InlineData("claude://upgrade", "x")]
    [InlineData("not an address", "x")]
    [InlineData(null, "x")]
    [InlineData("https://claude.ai/upgrade", null)]
    [InlineData("https://claude.ai/upgrade", "")]
    public void Only_web_pages_are_told(string? url, string? page) => Assert.Null(Of(url, page));

    [Fact]
    public void A_broken_message_is_none()
    {
        foreach (var broken in new JsonNode?[] { null, new JsonArray(1), new JsonObject { ["page"] = 1, ["url"] = true } })
            Assert.Null(MonitorWarning.OfPage("s1", "Nightly", broken, 5));
    }
}
