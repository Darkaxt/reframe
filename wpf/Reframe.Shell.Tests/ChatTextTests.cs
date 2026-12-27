using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class LocalFileTests
{
    const string Folder = @"C:\work\app";

    [Theory]
    [InlineData(@"C:\a\b.cs", PathKind.Local, @"C:\a\b.cs", null)]
    [InlineData("C:/a/b.cs:12", PathKind.Local, @"C:\a\b.cs", 12)]
    [InlineData("C:/a/b.cs:12:5", PathKind.Local, @"C:\a\b.cs", 12)]
    [InlineData("src/b.cs#L7-L9", PathKind.Local, @"C:\work\app\src\b.cs", 7)]
    [InlineData("../x.md", PathKind.Local, @"C:\work\x.md", null)]
    [InlineData("/c/Users/x/a.txt", PathKind.Local, @"C:\Users\x\a.txt", null)]
    [InlineData("file:///C:/a%20b/c.md", PathKind.Local, @"C:\a b\c.md", null)]
    [InlineData(@"\\server\share\a.md", PathKind.Network, null, null)]
    [InlineData("//server/share/a.md", PathKind.Network, null, null)]
    [InlineData("file://server/share/a.md", PathKind.Network, null, null)]
    [InlineData(@"\\wsl.localhost\Ubuntu\home\a.md", PathKind.Wsl, null, null)]
    [InlineData("/home/me/a.md", PathKind.Wsl, null, null)]
    [InlineData(@"\\.\PhysicalDrive0", PathKind.Device, null, null)]
    [InlineData(@"\\?\C:\a.md", PathKind.Device, null, null)]
    [InlineData("NUL", PathKind.Device, null, null)]
    [InlineData(@"C:\a\con.txt", PathKind.Device, null, null)]
    [InlineData(@"C:\a\b.txt:hidden", PathKind.Device, null, null)]
    [InlineData("https://example.com/a.md", PathKind.Web, null, null)]
    [InlineData("javascript:alert(1)", PathKind.None, null, null)]
    [InlineData("ms-settings:display", PathKind.None, null, null)]
    public void A_target_is_sorted_by_its_text(string target, PathKind kind, string? path, int? line)
    {
        var file = LocalFile.Of(target, Folder);
        Assert.Equal((kind, line), (file.Kind, kind == PathKind.Local ? file.Line : null));
        if (path is not null) Assert.Equal(path, file.Path);
    }

    [Fact]
    public void A_relative_path_of_a_wsl_thread_is_that_systems()
    {
        Assert.Equal(PathKind.Wsl, LocalFile.Of("src/a.cs", @"\\wsl.localhost\Ubuntu\home\me").Kind);
        Assert.Equal(PathKind.Network, LocalFile.Of("src/a.cs", @"\\server\share").Kind);
    }

    [Theory]
    [InlineData("a.ps1", false)]
    [InlineData("a.lnk", false)]
    [InlineData("a.exe", false)]
    [InlineData("a.js", false)]
    [InlineData("a.py", false)]
    [InlineData("a.url", false)]
    [InlineData("noextension", false)]
    [InlineData("a.md", true)]
    [InlineData("a.PNG", true)]
    [InlineData("a.cs", true)]
    public void Only_what_windows_does_not_run_opens(string file, bool opens) => Assert.Equal(opens, LocalFile.Opens(file));

    [Theory]
    [InlineData("src/a.cs", true)]
    [InlineData("a.cs:12", true)]
    [InlineData(@"C:\Program Files\x.txt", true)]
    [InlineData("git status", false)]
    [InlineData("x = a/b;", false)]
    [InlineData("https://example.com/a", false)]
    [InlineData("Name", false)]
    public void Inline_code_that_may_be_a_path(string text, bool may) => Assert.Equal(may, LocalFile.LooksLikePath(text));

    [Fact]
    public void Relative_paths_start_at_the_threads_folder()
    {
        Assert.Equal(@"src\a.cs", LocalFile.Relative(@"C:\work\app\src\a.cs", Folder));
        Assert.Equal(@"D:\a.cs", LocalFile.Relative(@"D:\a.cs", Folder));
    }
}

public class ChatErrorTests
{
    [Fact]
    public void A_usage_limit_says_when_it_ends()
    {
        var error = ChatError.From("usage_limit_reached", "You've hit your weekly limit · resets 9am (Europe/Madrid)");
        Assert.Equal(("Usage limit reached", true, "9am (Europe/Madrid)"), (error.Title, error.Limit, error.Until));
    }

    [Fact]
    public void The_providers_words_are_taken_out_of_their_json()
    {
        var error = ChatError.From("invalid_request", """API Error: 400 {"type":"error","error":{"type":"invalid_request_error","message":"The prompt is too long."}}""");
        Assert.Equal(("The provider refused the request", "The prompt is too long."), (error.Title, error.Message));
        Assert.Contains("invalid_request_error", error.Raw);
    }

    [Theory]
    [InlineData("unknown", "API Error: Connection error.", "Connection failed")]
    [InlineData("agy", "API error (attempt 3): request failed: dial tcp: lookup example.test: no such host", "Connection failed")]
    [InlineData("agy", "API error (attempt 1): transport error (Unavailable, HTTP 503): The service is currently unavailable.", "The provider is not available")]
    [InlineData("authentication_failed", "Please run /login", "Sign-in needed")]
    [InlineData("rate_limit", "Too many requests", "Too many requests")]
    [InlineData("unknown", "Something {broken", "The request failed")]
    public void The_title_names_the_failure(string kind, string text, string title) => Assert.Equal(title, ChatError.From(kind, text).Title);
}

public class CodeColorsTests
{
    [Fact]
    public async Task Code_gets_its_colours_and_unknown_languages_stay_plain()
    {
        const string code = "public class A\n{\n    // a comment\n    string s = \"text\";\n}";
        var runs = await CodeColors.Of(code, "csharp");
        Assert.True(runs.Select(r => r.Color).Distinct().Count() >= 3);
        Assert.All(runs, r => Assert.True(r.Start >= 0 && r.Start + r.Length <= code.Length && r.Color.StartsWith('#')));
        Assert.Contains(runs, r => code.Substring(r.Start, r.Length).Contains("a comment"));
        Assert.NotNull(CodeColors.Known(code, "csharp"));
        Assert.Empty(await CodeColors.Of("anything", "no-such-language"));
        Assert.Empty(await CodeColors.Of("anything", ""));
    }

    [Theory]
    [InlineData("bash")]
    [InlineData("ps1")]
    [InlineData("ts")]
    [InlineData("tsx")]
    [InlineData("py")]
    [InlineData("rust")]
    [InlineData("toml")]
    [InlineData("json")]
    [InlineData("yml")]
    [InlineData("src/app.cs")]
    [InlineData("diff")]
    public async Task The_words_agents_write_are_known(string word) =>
        Assert.NotEmpty(await CodeColors.Of("# x\n- a: \"b\"\n+if (x) { return 1; }\n[part]\nkey = \"v\"", word));

    /// <summary>The first use, 2,000 lines of two languages, and one line of 20,000 characters.</summary>
    [Fact]
    public async Task Long_code_is_coloured_in_time()
    {
        var cs = string.Join("\n", Enumerable.Range(0, 2000).Select(n => $"    public int Value{n}(string name, int count) => name.Length > {n} ? count * {n} : 0; // step {n}"));
        var ts = string.Join("\n", Enumerable.Range(0, 2000).Select(n => $"export const value{n} = (name: string): number => `${{name}}`.length + {n}; // step {n}"));
        var watch = System.Diagnostics.Stopwatch.StartNew();
        var first = await CodeColors.Of("int a;", "cs");
        var cold = watch.ElapsedMilliseconds;
        watch.Restart();
        var both = (await CodeColors.Of(cs, "cs"), await CodeColors.Of(ts, "ts"));
        var warm = watch.ElapsedMilliseconds;
        watch.Restart();
        await CodeColors.Of("var x = [" + string.Concat(Enumerable.Repeat("\"value\", ", 2220)) + "];", "js");
        var line = watch.ElapsedMilliseconds;
        Assert.True(cold < 5000 && warm < 8000 && line < 3000, $"first use {cold} ms, 2 x 2,000 lines {warm} ms, a long line {line} ms");
        Console.WriteLine($"colours: first use {cold} ms, 2 x 2,000 lines {warm} ms, a line of 20,000 characters {line} ms");
        Assert.NotEmpty(first);
        Assert.True(both.Item1.Count > 2000 && both.Item2.Count > 2000);
    }

    [Theory]
    [InlineData("python", "python", null, "python")]
    [InlineData("csharp title=\"My File.cs\"", "csharp", "My File.cs", "My File.cs")]
    [InlineData("ts:src/app.ts", "ts", "src/app.ts", "src/app.ts")]
    [InlineData("12:40:src/app.ts", "", "src/app.ts", "src/app.ts")]
    [InlineData("C:\\work\\a.cs", "", "C:\\work\\a.cs", "C:\\work\\a.cs")]
    [InlineData("", "", null, "text")]
    [InlineData("python src/tool.py", "python", "src/tool.py", "src/tool.py")]
    [InlineData("ts {1,3} \"src/app.ts\" https://x.org/y", "ts", "src/app.ts", "src/app.ts")]
    [InlineData("js showLineNumbers start=3", "js", null, "js")]
    [InlineData("ts title=\"   \" app.ts", "ts", "app.ts", "app.ts")]
    [InlineData("title=\"   \" app.ts", "", "app.ts", "app.ts")]
    [InlineData("ts .NET app.cs", "ts", "app.cs", "app.cs")]
    [InlineData(".NET app.cs", "", "app.cs", "app.cs")]
    [InlineData("ts src\\app.ts", "ts", "src\\app.ts", "src\\app.ts")]
    [InlineData("ts {path=src/app.ts}", "ts", "src/app.ts", "src/app.ts")]
    public void A_fence_names_a_language_a_file_or_both(string info, string language, string? file, string title)
    {
        var fence = CodeFence.Of(info);
        Assert.Equal((language, file, title), (fence.Language, fence.File, fence.Title));
    }

    /// <summary>t3code's own table (MarkdownCodeBlock.logic.test.ts).</summary>
    [Theory]
    [InlineData("title=\"   \" app.ts", "app.ts")]
    [InlineData("title=' ' file=src/main.ts", "src/main.ts")]
    [InlineData("title=\"\" app.ts", "app.ts")]
    [InlineData("title=\"My file\"", "My file")]
    [InlineData("./src/index.ts", "./src/index.ts")]
    [InlineData("../../package.json", "../../package.json")]
    [InlineData("/home/me/app/src/index.ts", "/home/me/app/src/index.ts")]
    [InlineData("/Users/me/app/package.json {1,3}", "/Users/me/app/package.json")]
    [InlineData("src/日本語.ts", "src/日本語.ts")]
    [InlineData("docs/cafe\u0301.md", "docs/cafe\u0301.md")]
    [InlineData(".gitignore", ".gitignore")]
    [InlineData("./.npmrc {2}", "./.npmrc")]
    [InlineData(".github/workflows/ci.yml", ".github/workflows/ci.yml")]
    [InlineData(".NET app.cs", "app.cs")]
    [InlineData("(auth)/[slug]/page.tsx", "(auth)/[slug]/page.tsx")]
    [InlineData("[[...slug]].tsx", "[[...slug]].tsx")]
    [InlineData("+page.svelte", "+page.svelte")]
    [InlineData("$postId.tsx", "$postId.tsx")]
    [InlineData("(Next.js 15) [Node.js 22] +1.5 $1.5M app/page.tsx", "app/page.tsx")]
    [InlineData("... metadata", null)]
    public void What_follows_the_language_names_a_file(string meta, string? file) => Assert.Equal(("ts", file), (CodeFence.Of("ts " + meta).Language, CodeFence.Of("ts " + meta).File));

    [Theory]
    [InlineData("bash", "$ npm test", true, "! npm test")]
    [InlineData("bash", "npm test\n", true, null)]
    [InlineData("bash", "\n\nnpm test", true, null)]
    [InlineData("bash", "\tnpm test", true, null)]
    [InlineData("fish", "ls", true, "Run this command in fish: ls")]
    [InlineData("cmd", "dir", false, "Run this command in cmd: dir")]
    [InlineData("bash", "npm test", false, "Run this command: npm test")]
    [InlineData("powershell", "Get-Item x", true, "Run this command in PowerShell: Get-Item x")]
    [InlineData("bash", "one\ntwo", true, null)]
    [InlineData("bash", "one &&", true, null)]
    [InlineData("bash", "echo \u202Etxt", true, null)]
    [InlineData("python", "print(1)", true, null)]
    public void Only_one_plain_shell_line_is_offered(string language, string code, bool bang, string? ask) => Assert.Equal(ask, CodeFence.Of(language).ToRun(code, true, bang));

    [Fact]
    public void A_block_still_being_written_is_not_offered() => Assert.Null(CodeFence.Of("bash").ToRun("rm -r build", false, true));

    [Fact]
    public void A_table_copies_as_markdown_csv_and_html()
    {
        var table = Assert.IsType<MdTable>(Assert.Single(MarkdownLite.Parse("| A | B |\n| :--- | ---: |\n| x\\|y | **1,5** |\n| <z> | |")));
        Assert.Equal("| A | B |\n| :--- | ---: |\n| x\\|y | **1,5** |\n| <z> |  |", MarkdownTable.Markdown(table));
        Assert.Equal("A,B\r\nx|y,\"1,5\"\r\n<z>,", MarkdownTable.Csv(table));
        Assert.Contains("<td>&lt;z&gt;</td><td></td>", MarkdownTable.Html(table));
    }

    [Fact]
    public void A_table_of_yours_keeps_its_tags_as_text()
    {
        const string text = "| A |\n| --- |\n| x<br>y |";
        Assert.Equal("A\r\n\"x\ny\"", MarkdownTable.Csv((MdTable)MarkdownLite.Parse(text)[0]));
        Assert.Equal("A\r\nx<br>y", MarkdownTable.Csv((MdTable)MarkdownLite.Parse(text, html: false)[0]));
    }

    [Fact]
    public void Html_for_the_clipboard_says_where_its_parts_are()
    {
        var bytes = System.Text.Encoding.UTF8.GetBytes(MarkdownTable.ClipboardHtml("<b>ä€</b>"));
        var said = System.Text.Encoding.UTF8.GetString(bytes);
        int At(string name) => int.Parse(System.Text.RegularExpressions.Regex.Match(said, name + @":(\d+)").Groups[1].Value);
        string Part(string from, string to) => System.Text.Encoding.UTF8.GetString(bytes[At(from)..At(to)]);
        Assert.Equal("<b>ä€</b>", Part("StartFragment", "EndFragment"));
        Assert.StartsWith("<html>", Part("StartHTML", "EndHTML"));
        Assert.Equal(bytes.Length, At("EndHTML"));
    }

    [Fact]
    public void Paths_written_in_a_message_are_found_without_its_marks() =>
        Assert.Equal(["C:\\a\\b.png", "D:/my files/c.txt"], LocalFile.In("See C:\\a\\b.png, and \"D:/my files/c.txt\". Not a/b or http://x/y.").Select(f => f.Path));
}
