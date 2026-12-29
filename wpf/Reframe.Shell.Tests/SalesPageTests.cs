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
