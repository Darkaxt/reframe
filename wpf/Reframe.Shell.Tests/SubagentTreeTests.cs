using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A thread another thread opened (open_thread) is listed as that thread's subagent, under it.</summary>
public class SubagentTreeTests
{
    static ListItem Thread(string id, string status, double at, string? openedBy = null) => new()
    {
        Kind = ListItemKind.App, Id = id, ClaudeSessionId = $"c-{id}", Label = id, Cwd = @"D:\P", Provider = "anthropic",
        Status = status, LastActiveAt = at, OpenedBy = openedBy,
    };

    static List<(string Label, int Depth, int Subagents, bool Shown)> Nested(IReadOnlyDictionary<string, bool>? shown, params ListItem[] items) =>
        [.. SidebarView.Nest(SidebarChats.Build(new SessionList { App = [.. items] }), shown).Select(n => (n.Chat.Label, n.Depth, n.Subagents + n.Ended, n.Shown))];

    [Fact]
    public void Subagents_follow_their_parent_even_when_they_were_used_later()
    {
        var shown = new Dictionary<string, bool> { [SidebarChats.ChatKey("c-lead")] = true };
        var rows = Nested(shown, Thread("lead", "idle", 10), Thread("other", "ended", 20), Thread("w1", "busy", 30, "lead"), Thread("w2", "ended", 5, "lead"));
        Assert.Equal([("other", 0, 0, false), ("lead", 0, 2, true), ("w1", 1, 0, false), ("w2", 1, 0, false)], rows);
    }

    [Fact]
    public void A_subagents_own_subagents_nest_under_it()
    {
        var items = new[] { Thread("navic", "idle", 10), Thread("ebook", "idle", 9, "navic"), Thread("puppet", "busy", 8, "ebook") };
        Assert.Equal([("navic", 0, 1, true), ("ebook", 1, 1, false)],
            Nested(new Dictionary<string, bool> { [SidebarChats.ChatKey("c-navic")] = true }, items));
        var both = new Dictionary<string, bool> { [SidebarChats.ChatKey("c-navic")] = true, [SidebarChats.ChatKey("c-ebook")] = true };
        Assert.Equal([("navic", 0, 1, true), ("ebook", 1, 1, true), ("puppet", 2, 0, false)], Nested(both, items));
    }

    [Fact]
    public void Subagents_are_hidden_by_default_even_while_they_run_and_the_user_can_choose()
    {
        var items = new[] { Thread("lead", "ended", 10), Thread("w1", "ended", 5, "lead") };
        Assert.Equal([("lead", 0, 1, false)], Nested(null, items));
        var key = SidebarChats.ChatKey("c-lead");
        Assert.Equal([("lead", 0, 1, true), ("w1", 1, 0, false)], Nested(new Dictionary<string, bool> { [key] = true }, items));
        var busy = new[] { Thread("lead", "ended", 10), Thread("w1", "busy", 5, "lead") };
        Assert.Equal([("lead", 0, 1, false)], Nested(null, busy));
        Assert.Equal([("lead", 0, 1, false)], Nested(new Dictionary<string, bool> { [key] = false }, busy));
    }

    [Fact]
    public void A_thread_whose_opener_is_not_listed_stands_alone()
    {
        Assert.Equal([("w1", 0, 0, false)], Nested(null, Thread("w1", "idle", 5, "gone")));
    }

    [Fact]
    public void A_subagent_in_another_folder_is_listed_under_its_opener_in_the_openers_project()
    {
        var lead = Thread("lead", "idle", 10);
        var worker = Thread("w1", "busy", 30, "lead") with { Cwd = @"D:\Workers" };
        FolderWorkspace Project(string cwd) => new() { Id = Workspaces.WorkspaceKey(cwd), Cwd = cwd, Name = cwd };
        var list = new SessionList { App = [lead, worker], FolderWorkspaces = [Project(@"D:\P"), Project(@"D:\Workers")] };
        var sections = SidebarView.Build(list, 100, subagentsShown: new Dictionary<string, bool> { [SidebarChats.ChatKey("c-lead")] = true });
        var main = sections.Projects.Single(p => p.Cwd == @"D:\P");
        Assert.Equal(["lead", "w1"], main.Chats.Select(c => c.Label));
        Assert.Equal([0, 1], main.Chats.Select(c => c.Depth));
        Assert.DoesNotContain(sections.Projects, p => p.Cwd == @"D:\Workers");
    }

    [Fact]
    public void A_subagents_subagent_goes_with_the_topmost_opener_even_in_its_openers_folder()
    {
        // Pathweft (D:\P) opened Index service (D:\Projects), which opened Index QA (D:\Projects too).
        var lead = Thread("lead", "idle", 10);
        var service = Thread("service", "idle", 20, "lead") with { Cwd = @"D:\Projects" };
        var qa = Thread("qa", "busy", 30, "service") with { Cwd = @"D:\Projects" };
        FolderWorkspace Project(string cwd) => new() { Id = Workspaces.WorkspaceKey(cwd), Cwd = cwd, Name = cwd };
        var list = new SessionList { App = [lead, service, qa], FolderWorkspaces = [Project(@"D:\P"), Project(@"D:\Projects")] };
        var shown = new Dictionary<string, bool> { [SidebarChats.ChatKey("c-lead")] = true, [SidebarChats.ChatKey("c-service")] = true };
        var sections = SidebarView.Build(list, 100, subagentsShown: shown);
        var main = sections.Projects.Single(p => p.Cwd == @"D:\P");
        Assert.Equal(["lead", "service", "qa"], main.Chats.Select(c => c.Label));
        Assert.Equal([0, 1, 2], main.Chats.Select(c => c.Depth));
        Assert.DoesNotContain(sections.Projects, p => p.Cwd == @"D:\Projects");
    }

    [Fact]
    public void The_count_leaves_out_ended_subagents_and_the_page_limit_counts_parents_only()
    {
        var items = new List<ListItem> { Thread("lead", "idle", 100), Thread("live", "busy", 50, "lead") };
        for (var n = 0; n < 30; n++) items.Add(Thread($"done{n}", "ended", n, "lead"));
        var shown = new Dictionary<string, bool> { [SidebarChats.ChatKey("c-lead")] = true };
        var rows = SidebarView.Nest(SidebarChats.Build(new SessionList { App = items }), shown, limit: 20);
        var lead = rows.Single(r => r.Depth == 0);
        Assert.Equal((1, 30, true), (lead.Subagents, lead.Ended, lead.Shown));
        Assert.Equal(1 + SidebarView.MaxSubagentRows, rows.Count);
    }

    static Dictionary<string, string?> Parents(params ListItem[] items) =>
        SidebarChats.Build(new SessionList { App = [.. items] }).ToDictionary(c => c.Label, c => c.ParentKey);

    [Fact]
    public void A_dragged_thread_is_listed_where_it_was_dropped_not_under_its_opener()
    {
        var parents = Parents(Thread("lead", "idle", 10), Thread("other", "idle", 9), Thread("w1", "idle", 5, "lead") with { SidebarParent = "other" });
        Assert.Equal(SidebarChats.ChatKey("c-other"), parents["w1"]);
        Assert.Null(Parents(Thread("lead", "idle", 10), Thread("w1", "idle", 5, "lead") with { SidebarParent = "" })["w1"]);
    }

    [Fact]
    public void A_loop_of_dragged_threads_keeps_both_listed_and_a_gone_parent_leaves_the_top_level()
    {
        var parents = Parents(Thread("a", "idle", 10) with { SidebarParent = "b" }, Thread("b", "idle", 9) with { SidebarParent = "a" });
        // The link that would close the loop is left out: a under b, b at the top (else neither would be listed).
        Assert.Equal(SidebarChats.ChatKey("c-b"), parents["a"]);
        Assert.Null(parents["b"]);
        Assert.Null(Parents(Thread("lead", "idle", 10), Thread("w1", "idle", 5, "lead") with { SidebarParent = "gone" })["w1"]);
    }

    static Dictionary<string, SessionRecord> Records(params (string Id, string? OpenedBy, string? SidebarParent)[] records) =>
        records.ToDictionary(r => r.Id, r => new SessionRecord { Id = r.Id, ClaudeSessionId = "c-" + r.Id, OpenedBy = r.OpenedBy, SidebarParent = r.SidebarParent });

    [Fact]
    public void A_drop_stores_where_the_thread_is_listed_and_null_where_its_opener_lists_it()
    {
        var sessions = Records(("lead", null, null), ("other", null, null), ("w1", "lead", null), ("w2", "w1", null));
        string? Drop(string dragged, string? target) =>
            SidebarDrop.TryDrop(sessions[dragged], target is null ? null : sessions[target], sessions, out var store) ? store : "refused";
        Assert.Equal("other", Drop("w1", "other"));
        Assert.Equal("", Drop("w1", null));
        Assert.Null(Drop("w1", "lead"));
        Assert.Null(Drop("lead", null));
        Assert.Equal("other", Drop("lead", "other"));
        // Not onto itself or a thread listed under it.
        Assert.Equal("refused", Drop("w1", "w1"));
        Assert.Equal("refused", Drop("w1", "w2"));
        Assert.Equal("refused", Drop("lead", "w2"));
        // Listed elsewhere by a drag: its own former children are no longer its descendants once moved away.
        sessions["w2"].SidebarParent = "";
        Assert.Equal("w2", Drop("lead", "w2"));
    }

    [Fact]
    public void A_name_two_threads_share_means_the_one_the_sender_works_with()
    {
        // "moved" was the lead's auditor; "new" took its place under the same name.
        var sessions = Records(("lead", null, null), ("moved", "lead", ""), ("new", "lead", null), ("sub", "moved", null), ("peer", null, null));
        string Own(string asker, params string[] named) =>
            string.Join(",", SidebarDrop.Own(asker, [.. named.Select(n => sessions[n])], sessions).Select(r => r.Id));
        Assert.Equal("new", Own("lead", "moved", "new"));
        Assert.Equal("moved", Own("sub", "moved", "new"));
        Assert.Equal("moved,new", Own("peer", "moved", "new"));
        // One match is taken as it is: by its id, the lead still reaches the moved thread.
        Assert.Equal("moved", Own("lead", "moved"));
    }
}
