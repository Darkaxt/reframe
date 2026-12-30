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
        // With the name it gave.
        var named = Deliveries.Notice(Asked("""[{ "kind": "unused", "delivery": "", "for": "o/r#5", "line": "o/r#8 parked: gone" }]"""), "Docs");
        Assert.Equal("Said for o/r#5, and not used:\no/r#8 parked: gone", named!.Value.Body);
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

    static JsonNode Request(string id, string events) => JsonNode.Parse($$"""{ "deliveryRecord": { "owner": "m1", "at": 5, "request": "{{id}}", "events": {{events}} } }""")!;

    [Fact]
    public void A_request_is_recorded_when_it_is_accepted_and_only_its_id_when_refused()
    {
        var profile = Directory.CreateTempSubdirectory("reframe-deliveries-").FullName;
        var file = Path.Combine(profile, Deliveries.RecordFile);
        const string Events = """[{"event":"ended","delivery":"A","word":"released: 1"},{"event":"opened","delivery":"B"}]""";
        // Nothing changes, or it is another thread's.
        foreach (var nothing in new JsonNode?[] { null, Asked("[]") }) Assert.False(Deliveries.Settle(nothing, "m1", true, profile));
        Assert.False(Deliveries.Settle(Request("1-a", Events), "s1", true, profile));
        Assert.False(File.Exists(file));

        var asked = Request("1-a", Events);
        Assert.True(Deliveries.Settle(asked, "m1", false, profile));
        Assert.True(Deliveries.Settle(asked, "m1", true, profile));
        const string Refused = """{"owner":"m1","at":5,"request":"1-a","events":[]}""";
        const string Accepted = """{"owner":"m1","at":5,"request":"1-a","events":""" + Events + "}";
        Assert.Equal($"{Refused}\n{Accepted}\n", File.ReadAllText(file));
        // After a line that was cut off it begins a new one, also while a host reads.
        File.WriteAllText(file, "{\"own");
        using (new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
            Assert.True(Deliveries.Settle(asked, "m1", true, profile));
        Assert.Equal("{\"own\n" + Accepted + "\n", File.ReadAllText(file));
        // One that cannot be written says so, and signals the event that the host made for it (#1047), accepted or refused.
        var id = Guid.NewGuid().ToString("N");
        EventWaitHandle Made(string request) => new(false, EventResetMode.ManualReset, $@"Local\reframe-delivery-{id}-{request}");
        using var accepted = Made("accepted");
        using var refused = Made("refused");
        using var written = Made("written");
        Assert.True(Deliveries.Settle(Request(id + "-written", Events), "m1", true, profile));
        File.SetAttributes(file, FileAttributes.ReadOnly);
        Assert.Throws<UnauthorizedAccessException>(() => Deliveries.Settle(Request(id + "-accepted", Events), "m1", true, profile));
        // Without an event (an older host) it is the same error.
        Assert.Throws<UnauthorizedAccessException>(() => Deliveries.Settle(Request(id + "-none", Events), "m1", true, profile));
        File.SetAttributes(file, FileAttributes.Normal);
        // Another program holds it: the other way for it to fail.
        using (new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.Read))
            Assert.Throws<IOException>(() => Deliveries.Settle(Request(id + "-refused", Events), "m1", false, profile));
        Assert.Equal((true, true, false), (accepted.WaitOne(0), refused.WaitOne(0), written.WaitOne(0)));
        File.Delete(file);
        Directory.Delete(profile);
    }

    [Fact]
    public void Names_the_workers_that_got_work_for_another_delivery()
    {
        var asked = Request("1-a", """[{ "event": "opened", "delivery": "B" }, { "event": "worker", "delivery": "B", "id": "w1" }, { "event": "worker", "id": "w2" }, 7]""");
        Assert.Equal([("w1", "B")], Deliveries.Moved(asked));
        Assert.Empty(Deliveries.Moved(Asked("[]")));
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
