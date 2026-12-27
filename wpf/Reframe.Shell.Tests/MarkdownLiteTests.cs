using System.Diagnostics;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class MarkdownLiteTests
{
    /// <summary>The blocks as one short line, so a test shows the whole structure.</summary>
    static string Show(string text) => string.Join(" ", MarkdownLite.Parse(text).Select(Show));

    static string Show(MdBlock block) => block switch
    {
        MdParagraph p => $"p({Show(p.Spans)})",
        MdHeading h => $"h{h.Level}({Show(h.Spans)})",
        MdCode c => $"code[{c.Info}{(c.Closed ? "" : " open")}]({c.Text.Replace("\n", "¶")})",
        MdQuote q => $"{q.Alert ?? "quote"}({string.Join(" ", q.Blocks.Select(Show))})",
        MdList l => $"{(l.Start is { } n ? "ol" + n : "ul")}({string.Join(" | ", l.Items.Select(i => (i.Done is { } d ? d ? "[x]" : "[ ]" : "") + string.Join(" ", i.Blocks.Select(Show))))})",
        MdTable t => $"table({string.Join(" / ", t.Rows.Select(r => string.Join(",", r)))};{string.Join(",", t.Align)})",
        MdDetails d => $"details({Show(d.Summary)}: {string.Join(" ", d.Blocks.Select(Show))})",
        MdRule => "rule",
        _ => "?",
    };

    static string Show(IEnumerable<MdSpan> spans) => string.Concat(spans.Select(s =>
    {
        var text = s.Image is { } image ? $"<img {image} {s.Text}>" : s.Code ? $"`{s.Text}`" : s.Text.Replace("\n", "¶");
        if (s.Italic) text = "<i>" + text + "</i>";
        if (s.Bold) text = "<b>" + text + "</b>";
        if (s.Strike) text = "<s>" + text + "</s>";
        return s.Link is { } link ? $"<a {link}>{text}</a>" : text;
    }));

    static string Inline(string text) => Show(MarkdownLite.Spans(text));

    [Theory]
    [InlineData("# One\nSome **bold** and `code`.\n\n- one\n2. two\n\n```cs\nvar x = 1;\n```\nend",
        "h1(One) p(Some <b>bold</b> and `code`.) ul(p(one)) ol2(p(two)) code[cs](var x = 1;) p(end)")]
    [InlineData("###### Six ##\nUnder\n===\nAlso\n---\n---\n***", "h6(Six) h1(Under) h2(Also) rule rule")]
    [InlineData("#hashtag\n#1 is not a heading", "p(#hashtag¶#1 is not a heading)")]
    [InlineData("In\n1999. It was", "p(In¶1999. It was)")]
    [InlineData("One\n=\nTwo\n-", "h1(One) h2(Two)")]
    public void Headings_rules_and_paragraphs(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("~~~ts title=\"a.ts\"\nlet a = `x`;\n```\n~~~", "code[ts title=\"a.ts\"](let a = `x`;¶```)")]
    [InlineData("````md\n```\ninner\n```\n````", "code[md](```¶inner¶```)")]
    [InlineData("```py\nprint(1)\n\n  more", "code[py open](print(1)¶¶  more)")]
    [InlineData("```inline``` is code", "p(`inline` is code)")]
    [InlineData("a:\n\n    indented\n\n      more\n\nend", "p(a:) code[](indented¶¶  more) p(end)")]
    [InlineData("```\n```", "code[]()")]
    [InlineData("```make\nall:\n\tcc a.c\n```", "code[make](all:¶\tcc a.c)")]
    [InlineData("\tone\n\t\ttwo", "code[](one¶\ttwo)")]
    [InlineData("- a\n\n  ```\n  \tx\n  ```", "ul(p(a) code[](\tx))")]
    [InlineData("    \u00A0", "code[](\u00A0)")]
    [InlineData("    a\n    \n\u00A0", "code[](a) p(\u00A0)")]
    public void Code_blocks(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("- a\n  - b\n    - c\n- d", "ul(p(a) ul(p(b) ul(p(c))) | p(d))")]
    [InlineData("1. a\n  - b\n    - c\n2. d", "ol1(p(a) ul(p(b) ul(p(c))) | p(d))")] // indented by two under "1. ", as agents do
    [InlineData("3. a\n4. b\n9. c", "ol3(p(a) | p(b) | p(c))")]
    [InlineData("- [ ] open\n- [x] done\n- [X] too", "ul([ ]p(open) | [x]p(done) | [x]p(too))")]
    [InlineData("1. First\n\n   ```sh\n   ls -la\n     x\n   ```\n\n   After\n2. Second", "ol1(p(First) code[sh](ls -la¶  x) p(After) | p(Second))")]
    [InlineData("1. First\n```sh\nls\n```\n2. Second", "ol1(p(First)) code[sh](ls) ol2(p(Second))")]
    [InlineData("- a\ngoes on\n\nend", "ul(p(a¶goes on)) p(end)")]
    [InlineData("- a\n* b", "ul(p(a)) ul(p(b))")]
    [InlineData("- a\n\t- b", "ul(p(a) ul(p(b)))")]
    [InlineData("0. a\n1. b", "ol0(p(a) | p(b))")]
    [InlineData("1\u0662. a", "p(1\u0662. a)")]
    [InlineData("- > quoted\n  > more", "ul(quote(p(quoted¶more)))")]
    public void Lists(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("> a\n> > b\n>\n> - c", "quote(p(a) quote(p(b)) ul(p(c)))")]
    [InlineData("> a\nlazy\n\nend", "quote(p(a¶lazy)) p(end)")]
    [InlineData("> [!WARNING]\n> Mind **this**", "Warning(p(Mind <b>this</b>))")]
    [InlineData("> [!Other]\n> text", "quote(p([!Other]¶text))")]
    [InlineData("> ```\n> x > y\n> ```", "quote(code[](x > y))")]
    [InlineData("> ```\n> \tx\n> ```", "quote(code[](\tx))")]
    public void Quotes_and_alerts(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("Before\n| Name | Size |\n| --- | ---: |\n| a | **1** |\n| b |\nafter", "p(Before) table(Name,Size / a,**1** / b;None,Right) p(after)")]
    [InlineData("a | b\n:-- | :-:\n1 \\| 2 | 3", "table(a,b / 1 | 2,3;Left,Center)")]
    [InlineData("| not a table |", "p(| not a table |)")]
    [InlineData("| a | b |\n| --- |", "p(| a | b |¶| --- |)")]
    public void Tables(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("<details>\n<summary>More **info**</summary>\n\n- a\n\n```\n</details>\n```\n</details>\nend", "details(More <b>info</b>: ul(p(a)) code[](</details>)) p(end)")]
    [InlineData("<details><summary>A</summary>in</details> out", "details(A: p(in)) p(out)")]
    [InlineData("<details>\n<details><summary>B</summary>\nx\n</details>\ny", "details(Details: details(B: p(x)) p(y))")]
    [InlineData("<div>kept</div>", "p(<div>kept</div>)")]
    public void Details(string text, string expected) => Assert.Equal(expected, Show(text));

    [Theory]
    [InlineData("*i* **b** ***bi*** ~~s~~ _i_ __b__", "<i>i</i> <b>b</b> <b><i>bi</i></b> <s>s</s> <i>i</i> <b>b</b>")]
    [InlineData("**bold *both* bold**", "<b>bold </b><b><i>both</i></b><b> bold</b>")]
    [InlineData("***a** b*", "<b><i>a</i></b><i> b</i>")]
    [InlineData("snake_case_name and 2*3*4 and ~5 ~6", "snake_case_name and 2<i>3</i>4 and ~5 ~6")]
    [InlineData("a **b and `c", "a **b and `c")]
    [InlineData("\\*not\\* &lt;b&gt; &amp; &nope; a<br>b", "*not* <b> & &nope; a¶b")]
    [InlineData("two  \nlines\\\nhere", "two¶lines¶here")]
    [InlineData("In C:\\_build\\.git and \\\\server\\$share", "In C:\\_build\\.git and \\\\server\\$share")]
    [InlineData("`` a`b `` and ` x `", "`a`b` and `x`")]
    public void Styles_escapes_and_breaks(string text, string expected) => Assert.Equal(expected, Inline(text));

    [Theory]
    [InlineData("See [the docs](https://example.com/a) or https://example.com/b. Done", "See <a https://example.com/a>the docs</a> or <a https://example.com/b>https://example.com/b</a>. Done")]
    [InlineData("(https://x.org/p) https://x.org/a_(b)", "(<a https://x.org/p>https://x.org/p</a>) <a https://x.org/a_(b)>https://x.org/a_(b)</a>")]
    [InlineData("**https://x.org**", "<b><a https://x.org>https://x.org</a></b>")]
    [InlineData("[a **b**](src/x.cs:12 \"title\")", "<a src/x.cs:12>a </a><a src/x.cs:12><b>b</b></a>")]
    [InlineData("[p](<D:/My files/a b.md>)", "<a D:/My files/a b.md>p</a>")]
    [InlineData("[p](D:\\_a\\b.md)", "<a D:\\_a\\b.md>p</a>")]
    [InlineData("<https://x.org> <me@x.org>", "<a https://x.org>https://x.org</a> <a mailto:me@x.org>me@x.org</a>")]
    [InlineData("![a chart](out/c.png) [![i](i.png)](https://x.org)", "<img out/c.png a chart> <a https://x.org><img i.png i></a>")]
    [InlineData("[a b](not a url) and [x]", "[a b](not a url) and [x]")]
    public void Links_and_pictures(string text, string expected)
    {
        // The order of <a> and <b> in Show is fixed: compare without it.
        static string Plain(string s) => s.Replace("<b><a https://x.org>https://x.org</a></b>", "<a https://x.org><b>https://x.org</b></a>");
        Assert.Equal(Plain(expected), Inline(text));
    }

    [Fact]
    public void Text_is_never_lost_and_thousands_of_marks_are_quick()
    {
        var watch = Stopwatch.StartNew();
        foreach (var unit in new[] { "*", "[", "[a](", "`", "~~", "_a*", "![", "> ", "- ", "<", "**a", "](", "\\", "&", "<details>", "|" })
        {
            var text = string.Concat(Enumerable.Repeat(unit, 5000));
            Assert.NotEmpty(MarkdownLite.Parse("x " + text));
            MarkdownLite.Parse(text);
        }
        Assert.True(watch.Elapsed.TotalSeconds < 5, $"took {watch.Elapsed.TotalSeconds:0.0} s");
        Assert.Equal("[[[ ** ]( ` <", string.Concat(MarkdownLite.Spans("[[[ ** ]( ` <").Select(s => s.Text)));
    }
}
