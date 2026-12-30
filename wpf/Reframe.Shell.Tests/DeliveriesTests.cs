using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class DeliveriesTests
{
    static JsonNode Asked(string lines) => JsonNode.Parse($$"""{ "name": "W", "delivers": "o/r#2", "deliveryLines": {{lines}} }""")!;

    [Fact]
    public void The_notification_names_the_thread_and_both_deliveries()
    {
        Assert.Equal(("Delivery ended: Docs", "o/r#1 has ended; work for o/r#2 goes on.\nreleased: 1.4.0"),
            Deliveries.Notice(Asked("""[{ "kind": "ended", "delivery": "o/r#1", "for": "o/r#2", "line": "released: 1.4.0" }]"""), "Docs"));
        Assert.Equal(("Second delivery: Docs", "o/r#2 is open beside o/r#1.\nowner: do both"),
            Deliveries.Notice(Asked("""[{ "kind": "owner", "delivery": "o/r#2", "for": "o/r#1", "line": "owner: do both" }]"""), "Docs"));
        Assert.Equal(("Repair goes first: Docs", "o/r#2 goes before o/r#1.\nrepair: 1.4.0 does not start"),
            Deliveries.Notice(Asked("""[{ "kind": "repair", "delivery": "o/r#2", "for": "o/r#1", "line": "repair: 1.4.0 does not start" }]"""), "Docs"));
        // Several lines of one request are one notification.
        var both = Deliveries.Notice(Asked("""[{ "kind": "ended", "delivery": "A", "for": "C", "line": "parked: waits" }, { "kind": "owner", "delivery": "C", "for": "B", "line": "owner: go" }]"""), "Docs");
        Assert.Equal(("Deliveries changed: Docs", "A has ended; work for C goes on.\nparked: waits\nC is open beside B.\nowner: go"), both);
        // What was said without effect is shown as that, and does not name the change.
        const string Unused = """{ "kind": "unused", "delivery": "", "for": "o/r#2", "line": "repair: 1.0 does not start" }""";
        Assert.Equal(("No delivery changed: Docs", "Said for o/r#2, and not used:\nrepair: 1.0 does not start"), Deliveries.Notice(Asked($"[{Unused}]"), "Docs"));
        var mixed = Deliveries.Notice(Asked($$"""[{ "kind": "ended", "delivery": "A", "for": "o/r#2", "line": "released: 1" }, {{Unused}}]"""), "Docs");
        Assert.Equal(("Delivery ended: Docs", "A has ended; work for o/r#2 goes on.\nreleased: 1\nSaid for o/r#2, and not used:\nrepair: 1.0 does not start"), mixed);
        // The record could not be read.
        var unknown = Deliveries.Notice(Asked("""[{ "kind": "ended", "delivery": "", "for": "C", "line": "released: 2" }]"""), "Docs");
        Assert.Equal("C begins; the one before it is not known.\nreleased: 2", unknown!.Value.Body);
        foreach (var nothing in new JsonNode?[] { null, new JsonArray(), JsonNode.Parse("{}"), Asked("[]"), Asked("[1, {}]"), Asked("\"x\"") })
            Assert.Null(Deliveries.Notice(nothing, "Docs"));
    }

    [Fact]
    public void A_click_on_it_leads_to_the_thread_and_other_ids_stay()
    {
        var id = Deliveries.ToastId("s-1", 5);
        Assert.NotEqual(id, Deliveries.ToastId("s-1", 6));
        Assert.Equal("s-1", Deliveries.ThreadOfToast(Notifications.SessionFromActivation("reframe-session=" + Uri.EscapeDataString(id))!));
        Assert.Equal("s-1", Deliveries.ThreadOfToast("s-1"));
    }

    [Fact]
    public void A_refused_request_is_withdrawn_by_its_id()
    {
        var profile = Directory.CreateTempSubdirectory("reframe-deliveries-").FullName;
        var file = Path.Combine(profile, "deliveries-withdrawn.txt");
        Assert.False(Deliveries.Withdraw(JsonNode.Parse("""{ "name": "W" }"""), profile));
        Assert.False(Deliveries.Withdraw(null, profile));
        Assert.False(File.Exists(file));
        Assert.True(Deliveries.Withdraw(JsonNode.Parse("""{ "deliveryRequest": "18a-1f" }"""), profile));
        Assert.True(Deliveries.Withdraw(JsonNode.Parse("""{ "deliveryRequest": "18b-1f" }"""), profile));
        Assert.Equal("18a-1f\n18b-1f\n", File.ReadAllText(file));
        File.Delete(file);
        Directory.Delete(profile);
    }

    [Fact]
    public void Names_the_workers_that_got_work_for_another_delivery()
    {
        var (workers, delivers) = Deliveries.Moved(JsonNode.Parse("""{ "wake": "W", "delivers": "o/r#2", "deliveryOf": ["w1", 2] }"""));
        Assert.Equal(["w1"], workers);
        Assert.Equal("o/r#2", delivers);
        Assert.Empty(Deliveries.Moved(Asked("[]")).Workers);
    }

    [Fact]
    public async Task Only_a_workers_row_says_what_it_delivers()
    {
        var state = new AppState();
        foreach (var role in new[] { "worker", "service" })
            state.Sessions[role] = new SessionRecord { Id = role, ClaudeSessionId = "c-" + role, Cwd = @"D:\p", Role = role, Delivers = "o/r#2", Launch = new LaunchOptions { Provider = "anthropic" } };
        var list = await SessionListBuilder.BuildAsync(new ListSources
        {
            State = state, StatusOf = _ => "ended", Running = [], Transcripts = new MemoryTranscriptSource([]), Wsl = [], WslStopped = [],
        }, "", SessionListBuilder.Page);
        var shown = list.App.ToDictionary(item => item.Id!, item => item.Delivers);
        Assert.Equal(("o/r#2", null), (shown["worker"], shown["service"]));
        Assert.Equal("Delivers: o/r#2", Deliveries.RowLine("o/r#2"));
        Assert.Equal("", Deliveries.RowLine(null));
    }
}
