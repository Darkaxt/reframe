using System.Windows;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;
using System.Windows.Threading;

namespace Reframe.Shell;

sealed partial class ChatView
{
    // --diag-capture only. Drive the same pending rows and preview controls as the agent composer.
    async Task CheckInterviewsAsync(string dir)
    {
        foreach (var command in new[]
        {
            "/plan", "/plan open", "/plan describe work", "/plan leave", "/clear", "/search help", "/lsp status",
            "/diagnostics", "/reload-plugins", "/jobs", "/jobs list", "/status", "/model", "/model example",
            "/effort", "/effort high", "/context", "/skills", "/commands", "/models", "/tasks", "/todos", "/usage",
            "/compact", "/repomap", "/repomap --tokens 8192", "/export", "/export log.md", "/goal clear", "/goal write tests",
        })
        {
            Sent(command, 0);
            if (pendingView is not null) throw new InvalidOperationException($"Phantom pending command: {command}");
        }
        foreach (var prompt in new[] { "hello", "/my-skill status", "/status details", "/plan-more", "/goal" })
        {
            Sent(prompt, 0);
            if (pendingView is null || pending.Count != 1) throw new InvalidOperationException($"Missing pending prompt: {prompt}");
            pending.Clear();
            ShowPending(false);
        }

        var frame = new StackPanel { Background = Brushes.White };
        var plan = (ScrollViewer)AgentInterviewCommon.InertPreview("Revised fixture plan", true, false, false, "PreviewCheck");
        var option = new ContentControl { Width = 340, Height = 140 };
        var wide = new string('W', 180) + " END";
        var links = "[Guide](docs/a.md)\n[Guide](docs/b.md)\n" + wide;
        var draft = AgentQuestions.DraftSource(links);
        draft.Width = 340;
        draft.Height = 120;
        frame.Children.Add(new ContentControl { Content = plan, Width = 340, Height = 140 });
        frame.Children.Add(option);
        frame.Children.Add(draft);
        using var popup = DiagCapture.Host(frame);
        async Task Layout() => await frame.Dispatcher.InvokeAsync(frame.UpdateLayout, DispatcherPriority.ApplicationIdle);
        option.Content = AgentQuestions.OptionPreview("iiii | A\nWWWW | B", true, false, false, "AsciiOption");
        await Layout();
        if (plan.Content is not RichTextBox prose || prose.ActualWidth < 280 || plan.ScrollableHeight > 0 || plan.Background != B("terminalBrush"))
            throw new InvalidOperationException("Formatted proposal lost viewport width or its chat background.");
        if (option.Content is not ScrollViewer { Content: RichTextBox box } || box.ActualWidth < 280 ||
            box.Document.Blocks.FirstBlock is not Paragraph paragraph)
            throw new InvalidOperationException("Missing option preview.");
        var first = paragraph.ContentStart.GetNextInsertionPosition(LogicalDirection.Forward) ?? paragraph.ContentStart;
        var second = first.GetLineStartPosition(1) ?? throw new InvalidOperationException("Missing second ASCII row.");
        static double Separator(TextPointer start)
        {
            var p = start;
            while (p.GetPointerContext(LogicalDirection.Forward) != TextPointerContext.Text ||
                   !p.GetTextInRun(LogicalDirection.Forward).StartsWith('|'))
                p = p.GetNextInsertionPosition(LogicalDirection.Forward) ?? throw new InvalidOperationException("Missing separator.");
            var bounds = p.GetCharacterRect(LogicalDirection.Forward);
            if (bounds.IsEmpty || bounds.Height <= 0) throw new InvalidOperationException("Separator has no layout.");
            return bounds.X;
        }
        if (Math.Abs(Separator(first) - Separator(second)) > 1)
            throw new InvalidOperationException("Option preview columns are misaligned.");
        if (!draft.IsReadOnly || AgentInterviewCommon.NormalizeLineEndings(draft.Text) != links || draft.ExtentWidth <= draft.ViewportWidth)
            throw new InvalidOperationException("Expanded draft lost its links or horizontal scroll range.");
        DiagCapture.Save(popup, frame, dir, "agent-interview-preview");
        draft.ScrollToHorizontalOffset(draft.ExtentWidth);
        option.Content = AgentQuestions.OptionPreview($"```rust\n{wide}\n```", true, false, false, "WideOption");
        await Layout();
        if (draft.HorizontalOffset + draft.ViewportWidth < draft.ExtentWidth - 1 ||
            option.Content is not ScrollViewer { Content: RichTextBox code } || code.ActualWidth < 280 ||
            !new TextRange(code.Document.ContentStart, code.Document.ContentEnd).Text.Contains(wide, StringComparison.Ordinal))
            throw new InvalidOperationException("Wide draft or fenced option lost its end.");
        DiagCapture.Save(popup, frame, dir, "agent-interview-wide");
    }
}
