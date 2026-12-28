using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class FolderLedgerTests : IDisposable
{
    static readonly DateTimeOffset Now = DateTimeOffset.UtcNow;
    readonly string root = Directory.CreateTempSubdirectory("reframe-ledger-").FullName;
    readonly LedgerRoot temp, projects;
    readonly LedgerPlaces places;

    public FolderLedgerTests()
    {
        (temp, projects) = (new(Path.Combine(root, "Temp"), true), new(Path.Combine(root, "Projects"), false));
        places = new([temp, projects, new(Path.Combine(root, "Away"), false)], Path.Combine(root, "owners.json"), Path.Combine(root, "ledger.json"), Path.Combine(root, "sizes.json"));
        Directory.CreateDirectory(temp.Path);
        Directory.CreateDirectory(projects.Path);
    }

    public void Dispose() => Directory.Delete(root, true);

    string Folder(LedgerRoot under, string name, int bytes, string? says = null, double untouchedDays = 0)
    {
        var path = Directory.CreateDirectory(Path.Combine(under.Path, name)).FullName;
        var file = Path.Combine(path, "f.bin");
        File.WriteAllBytes(file, new byte[bytes]);
        if (says is not null) File.WriteAllText(Path.Combine(path, TempCleanup.KeepFile), says);
        var at = Now.UtcDateTime.AddDays(-untouchedDays);
        foreach (var each in Directory.GetFiles(path)) File.SetLastWriteTimeUtc(each, at);
        Directory.SetLastWriteTimeUtc(path, at);
        return path;
    }

    void Records(params (string Path, string Thread, DateTimeOffset At)[] made) => File.WriteAllText(places.Records, new JsonObject
    {
        ["folders"] = new JsonObject(made.Select(m => KeyValuePair.Create(m.Path.ToLowerInvariant(), (JsonNode?)new JsonObject { ["thread"] = m.Thread, ["project"] = @"C:\work", ["at"] = m.At.ToString("O") }))),
    }.ToJsonString());

    /// <summary>An index that answers from the disk, as the installed one would.</summary>
    static FolderIndex Index() => new(Answer);

    static string Answer(IReadOnlyList<string> args)
    {
        long Size(string folder) => new DirectoryInfo(folder).EnumerateFiles("*", SearchOption.AllDirectories).Sum(f => f.Length);
        if (args[0] == "sizes") return $"{args[1]}\t{Size(args[1])}\t3 files, 2 folders\n";
        var asked = args[1].Split('"')[1];
        var hits = args[1].StartsWith("folder:", StringComparison.Ordinal)
            ? new DirectoryInfo(asked).EnumerateDirectories().Select(d => (Info: (FileSystemInfo)d, Size: Size(d.FullName)))
            : new DirectoryInfo(asked).EnumerateFiles("*", SearchOption.AllDirectories).OrderByDescending(f => f.LastWriteTimeUtc).Take(1).Select(f => (Info: (FileSystemInfo)f, Size: f.Length));
        return new JsonObject
        {
            ["ok"] = true,
            ["hits"] = new JsonArray(hits.Select(h => (JsonNode?)new JsonObject
            {
                ["path"] = h.Info.FullName, ["size"] = h.Size, ["created"] = h.Info.CreationTimeUtc.ToFileTimeUtc(), ["modified"] = h.Info.LastWriteTimeUtc.ToFileTimeUtc(),
            }).ToArray()),
        }.ToJsonString();
    }

    static DiskThreadInfo Thread(string id, string lifecycle = "open") => new(id, "", "Thread " + id, lifecycle, null, @"C:\work");

    [Fact]
    public void The_index_lists_every_folder_and_agrees_with_walking_the_recorded_ones()
    {
        var scratch = Folder(temp, "scratch", 100, untouchedDays: 2);
        var made = Folder(projects, "made", 300);
        Folder(projects, "found", 500);
        Folder(temp, "llm-coordinator-gate", 9);
        // Its command named it, but it was made long after: not by that command.
        var later = Folder(projects, "later", 5);
        File.WriteAllText(places.Owners, new JsonObject { ["owners"] = new JsonObject { [scratch.ToLowerInvariant()] = "s1" } }.ToJsonString());
        Records((made, "s2", Now.AddMinutes(-1)), (later, "s2", Now.AddDays(-3)), (scratch, "other", Now));

        var all = FolderLedger.Read(places, [Thread("s1"), Thread("s2")], Now, Index());
        Assert.Equal(["found", "made", "later", "scratch"], all.Folders.Select(f => Path.GetFileName(f.Path)));
        Assert.Equal([null, "Thread s2", null, "Thread s1"], all.Folders.Select(f => f.ThreadName));
        Assert.Equal([null, @"C:\work", null, @"C:\work"], all.Folders.Select(f => f.Project));
        Assert.All(all.Roots, r => Assert.True(r.Listed));
        Assert.Equal([109L, 805L], all.Roots.Select(r => r.Bytes!.Value)); // the root that is away is left out

        var walked = FolderLedger.Read(places, [Thread("s1"), Thread("s2")], Now);
        Assert.All(walked.Roots, r => Assert.False(r.Listed));
        Assert.Equal(["later", "made", "scratch"], walked.Folders.Select(f => Path.GetFileName(f.Path)).Order());
        foreach (var one in walked.Folders)
        {
            var same = all.Folders.Single(f => f.Path.Equals(one.Path, StringComparison.OrdinalIgnoreCase));
            Assert.Equal((same.Bytes, same.NewestUtc, same.ThreadId, same.State), (one.Bytes, one.NewestUtc, one.ThreadId, one.State));
        }

        // A drive the index does not have, or an index that fails: walked too.
        foreach (var answer in new[] { """{"ok":true,"hits":[]}""", "", null })
            Assert.Equal(3, FolderLedger.Read(places, [Thread("s1")], Now, new FolderIndex(_ => answer)).Folders.Count);
    }

    [Fact]
    public void An_index_that_stops_answering_leaves_ages_unknown_and_is_not_asked_again()
    {
        var mine = Folder(temp, "mine", 10, untouchedDays: 20);
        for (var n = 0; n < 12; n++) Folder(temp, "found" + n, 1, untouchedDays: 20);
        Records((mine, "s1", Now.AddDays(-20)));
        // It lists the folders, then fails: no answer, or a hit from elsewhere.
        foreach (var bad in new[] { null, """{"ok":true,"hits":[{"path":"C:\\elsewhere\\f.bin","modified":134000000000000000}]}""" })
        {
            var asked = 0;
            var ledger = FolderLedger.Read(places with { Roots = [temp] }, [Thread("s1")], Now, new FolderIndex(args =>
            {
                if (args[0] == "query" && args[1].StartsWith("folder:", StringComparison.Ordinal)) return Answer(args);
                Interlocked.Increment(ref asked);
                return bad;
            }));
            Assert.InRange(asked, 1, 4); // those asked at the same time
            Assert.Equal((13, FolderState.Forgotten), (ledger.Folders.Count, ledger.Folders.Single(f => f.ThreadId == "s1").State));
            Assert.All(ledger.Folders.Where(f => f.ThreadId is null), f => Assert.Equal((null, FolderState.Disposable), (f.NewestUtc, f.State)));
            Assert.Null(Assert.Single(ledger.Roots).Bytes);
            Assert.DoesNotContain("found", string.Concat(TempCleanup.Round(ledger, new HashSet<string> { "s1" }, "m", Now).Select(r => r.Message)));
        }
    }

    [Fact]
    public void A_folders_own_file_says_when_it_ends()
    {
        var today = DateOnly.FromDateTime(Now.LocalDateTime);
        Folder(projects, "today", 1, $"until: {today:yyyy-MM-dd}\r\nThe demo.");
        Folder(projects, "yesterday", 1, $"until: {today.AddDays(-1):yyyy-MM-dd}");
        Folder(projects, "for-good", 1, "The archive of old captures.");
        Folder(projects, "says-nothing", 1);
        Folder(temp, "scratch", 1);
        Folder(temp, "old-scratch", 1, untouchedDays: 20);
        foreach (var version in new[] { "1.9.0", "1.10.0", "1.11.0-rc1" }) Folder(projects, "app-" + version, 1, "keep: last 1");
        foreach (var (name, origin) in new[] { ("out", "https://github.com/acme/alpha.git"), ("not-out", "git@github.com:acme/alpha"), ("elsewhere", "https://example.com/acme/alpha.git") })
        {
            var git = Directory.CreateDirectory(Path.Combine(Folder(projects, name, 1, name == "out" ? "until: release 1.2.0" : "until: release v9"), ".git"));
            File.WriteAllText(Path.Combine(git.FullName, "config"), $"[remote \"other\"]\n\turl = https://github.com/acme/wrong\n[remote \"origin\"]\n\turl = {origin}\n");
        }

        var ledger = FolderLedger.Read(places, [], Now, Index(), (repo, version) => repo == "acme/alpha" ? version == "1.2.0" : null);
        var states = ledger.Folders.ToDictionary(f => Path.GetFileName(f.Path), f => f.State);
        Assert.Equal(["app-1.9.0", "out", "yesterday"], states.Where(s => s.Value == FolderState.Expired).Select(s => s.Key).Order());
        Assert.Equal(["app-1.10.0", "app-1.11.0-rc1", "elsewhere", "for-good", "not-out", "today"], states.Where(s => s.Value == FolderState.Kept).Select(s => s.Key).Order(StringComparer.Ordinal));
        Assert.Equal((FolderState.Undeclared, FolderState.Disposable, FolderState.Forgotten), (states["says-nothing"], states["scratch"], states["old-scratch"]));
        // Those to look at come first.
        Assert.Equal([0, 0, 0, 1, 2], ledger.Folders.Take(5).Select(f => (int)f.State));
        Assert.Equal("The demo.", ledger.Folders.Single(f => f.Path.EndsWith("today", StringComparison.Ordinal)).Term.Purpose);
        Assert.Contains("no checkout", ledger.Folders.Single(f => f.Path.EndsWith("elsewhere", StringComparison.Ordinal)).End);
    }

    [Theory]
    [InlineData("until: 2027-01-31 the demo", TermKind.Date, "the demo")]
    [InlineData("UNTIL: release v1.2.0\nA build", TermKind.Release, "A build")]
    [InlineData("keep: last 3", TermKind.KeepLast, "")]
    [InlineData("keep: last 0", TermKind.Permanent, "keep: last 0")]
    [InlineData("until: 2027-02-31", TermKind.Permanent, "until: 2027-02-31")]
    [InlineData("until: soon", TermKind.Permanent, "until: soon")]
    [InlineData("", TermKind.Permanent, "")]
    public void The_first_line_names_the_end(string text, TermKind kind, string purpose)
    {
        var term = FolderTerm.Parse(text);
        Assert.Equal((kind, purpose), (term.Kind, term.Purpose));
    }

    [Fact]
    public void Only_versions_and_dates_set_folders_of_a_kind_apart()
    {
        string[] names = ["app-0.9.9", "app-0.10.1", "App-v0.11.0", "app-0.9.9-debug", "x264-1", "x265-2", "log-2026-12-01", "log-2026-12-20", "log-20270101"];
        Assert.Equal(2, FolderKinds.Newer("app-0.9.9", names));
        Assert.Equal(0, FolderKinds.Newer("App-v0.11.0", names));
        Assert.Equal(0, FolderKinds.Newer("x264-1", names));
        Assert.Equal(2, FolderKinds.Newer("log-2026-12-01", names));
        Assert.Equal(0, FolderKinds.Newer("app-0.9.9-debug", names));
    }

    [Theory]
    // However a date is written.
    [InlineData("log-20270101", "log-2027-02-01", true)]
    [InlineData("log-2027_01_01", "log-20270101", false)]
    [InlineData("log-20270101-0900", "log-2027-01-01_10-30", true)]
    // The time is in one name only.
    [InlineData("log-20270101", "log-20270101-0900", false)]
    // A number that is no version of it, or several of which none stands out.
    [InlineData("build-32-1.0", "build-64-1.0", false)]
    [InlineData("build-32-1.0", "build-32-1.1", true)]
    [InlineData("run-1-2", "run-1-3", false)]
    [InlineData("app-1.0-20270101", "app-1.1-20270201", false)]
    [InlineData("app-2026-13-45", "app-2026-14-45", false)]
    [InlineData("app-20271399", "app-20271400", true)]
    [InlineData("app-5", "app-20270101", false)]
    [InlineData("app-1.0", "app-v1.0.0", false)]
    [InlineData("app-1.9a", "app-2.9a", false)]
    [InlineData("app-99", "app-100", true)]
    public void One_folder_is_newer_than_another_only_when_their_names_say_so(string name, string other, bool newer) =>
        Assert.Equal(newer ? 1 : 0, FolderKinds.Newer(name, [name, other]));

    [Theory]
    [InlineData("v1.2.0", new[] { "v1.2.0", "1.2.0" })]
    [InlineData("1.2.0", new[] { "1.2.0", "v1.2.0" })]
    [InlineData("V1.2.0-RC1", new[] { "V1.2.0-RC1", "v1.2.0-RC1", "1.2.0-RC1" })]
    [InlineData("vv1", new string[0])]
    [InlineData("v", new string[0])]
    [InlineData("next", new string[0])]
    [InlineData("1.2/..", new string[0])]
    public void A_release_is_asked_for_by_the_tags_it_may_have(string version, string[] tags) => Assert.Equal(tags, FolderReleases.Tags(version));

    [Theory]
    [InlineData("https://github.com/acme/alpha.git", true)]
    [InlineData("https://token@github.com/acme/alpha", true)]
    [InlineData("ssh://git@github.com:22/acme/alpha.git", true)]
    [InlineData("git@github.com:acme/alpha.git", true)]
    [InlineData("https://notgithub.com/acme/alpha.git", false)]
    [InlineData("https://example.com/github.com/acme/alpha", false)]
    [InlineData("git@example.com:github.com/acme/alpha", false)]
    [InlineData("https://github.com.example.com/acme/alpha", false)]
    public void Only_a_checkout_from_GitHub_itself_has_a_repository(string origin, bool there)
    {
        var git = Directory.CreateDirectory(Path.Combine(Folder(projects, "checkout", 1), ".git")).FullName;
        File.WriteAllText(Path.Combine(git, "config"), $"[remote \"origin\"]\n\turl = {origin}\n");
        Assert.Equal(there ? "acme/alpha" : null, FolderReleases.Repository(Path.Combine(projects.Path, "checkout")));
    }

    [Fact]
    public void A_root_whose_size_was_not_known_has_no_growth_and_an_empty_one_does()
    {
        var grows = Folder(projects, "grows", 100);
        FolderIndex Unsized() => new(args => args[0] == "sizes" ? $"{args[1]}\t(not indexed)\n" : Answer(args));
        FolderSizes.Add(places.Sizes, FolderLedger.Read(places, [], Now, Unsized()), Now.AddDays(-7));
        var week = Assert.Single(FolderSizes.Load(places.Sizes));
        Assert.Equal(2, week.Roots.Values.Count(v => v is null));
        File.WriteAllBytes(Path.Combine(grows, "more.bin"), new byte[50]);
        var ledger = FolderLedger.Read(places, [], Now, Index());
        Assert.Equal((50L, null), (Assert.Single(ledger.Folders).Growth, ledger.Roots.Single(r => r.Root == projects).Growth));

        File.Delete(places.Sizes);
        FolderSizes.Add(places.Sizes, FolderLedger.Read(places, [], Now, Index()), Now.AddDays(-7));
        Folder(temp, "first", 30);
        Assert.Equal(30, FolderLedger.Read(places, [], Now, Index()).Roots.Single(r => r.Root == temp).Growth); // from nothing
    }

    [Fact]
    public void Sizes_are_kept_for_eight_weeks_and_growth_is_since_the_week_before()
    {
        var grows = Folder(projects, "grows", 100);
        Folder(projects, "shrinks", 100);
        for (var week = 10; week >= 1; week--)
            FolderSizes.Add(places.Sizes, FolderLedger.Read(places, [], Now, Index()), Now.AddDays(-7 * week));
        var weeks = FolderSizes.Load(places.Sizes);
        Assert.Equal(FolderSizes.Weeks, weeks.Count);
        Assert.True(FolderSizes.Due(weeks, Now));
        Assert.False(FolderSizes.Due(weeks, Now.AddDays(-1)));

        File.WriteAllBytes(Path.Combine(grows, "more.bin"), new byte[50]);
        File.WriteAllBytes(Path.Combine(projects.Path, "shrinks", "f.bin"), new byte[30]);
        Folder(projects, "new", 7);
        var ledger = FolderLedger.Read(places, [], Now, Index());
        Assert.Equal([("grows", 50L), ("new", 7L), ("shrinks", -70L)], ledger.Folders.Select(f => (Path.GetFileName(f.Path), f.Growth!.Value)).Order());
        Assert.Equal(-13, ledger.Roots.Single(r => r.Root == projects).Growth);
        Assert.Equal(weeks[^1].At, ledger.ComparedWith);

        // Taken a moment ago: compared with the week before all the same.
        FolderSizes.Add(places.Sizes, ledger, Now);
        Assert.Equal(weeks[^1].At, FolderSizes.Before(FolderSizes.Load(places.Sizes), Now.AddHours(1))!.At);
        Assert.Null(FolderSizes.Before([weeks[0]], weeks[0].At.AddHours(2)));
    }

    [Fact]
    public void Whole_drives_and_the_system_and_user_folders_are_no_roots()
    {
        var user = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        string[] no =
        [
            @"C:\", "D:", @"D:\", "relative", @"\\server\share\x", @"\\wsl$\Ubuntu\home", @"D:\Temp", @"D:\Temp\inside",
            Environment.GetFolderPath(Environment.SpecialFolder.Windows), Environment.GetFolderPath(Environment.SpecialFolder.System),
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles) + @"\Some app", user, Path.GetDirectoryName(user)!,
            Path.Combine(user, "Documents"), Path.Combine(user, ".claude", "projects"), Path.Combine(user, "AppData", "Local", "x"),
            @"D:\Projects", @"D:\Projects\Alpha", @"d:\projects\",
        ];
        Assert.All(no, path => Assert.NotNull(LedgerRoots.Refusal(path, [@"D:\Projects"])));
        string[] yes = [@"D:\Tools", @"D:\Projects2", @"D:\Temporary", Path.Combine(user, "source"), Path.Combine(user, "Documents", "Work")];
        Assert.All(yes, path => Assert.Null(LedgerRoots.Refusal(path, [@"D:\Projects"])));
        Assert.Contains("D:", LedgerRoots.Refusal(@"D:\Work", [@"D:\Work\Alpha"])!, StringComparison.Ordinal);
    }

    [Fact]
    public void Added_folders_are_saved_and_told_to_the_host()
    {
        var preferences = new Preferences();
        Assert.True(Settings.Apply(preferences, new PreferencesPatch { LedgerFolders = [@"D:\Projects\", @"C:\", @"D:\Projects\Alpha"] }));
        Assert.Equal([@"D:\Projects"], preferences.LedgerFolders);
        Assert.Equal([(@"D:\Temp", true), (@"E:\Temp", true), (@"D:\Projects", false)], LedgerRoots.All(preferences.LedgerFolders).Select(r => (r.Path, r.Temp)));
        LedgerRoots.Write(root, preferences.LedgerFolders);
        Assert.Equal("""{"roots":["D:\\Projects"]}""", File.ReadAllText(Path.Combine(root, LedgerRoots.File)));
        Assert.True(Settings.Apply(preferences, new PreferencesPatch { LedgerFolders = [] }));
        Assert.Null(preferences.LedgerFolders);
    }
}
