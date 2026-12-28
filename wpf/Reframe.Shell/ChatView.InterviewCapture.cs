using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;
using System.Windows.Threading;

namespace Reframe.Shell;

sealed partial class ShellController
{
    internal void CaptureSubmit(string id, AgentSubmission turn)
    {
        if (Fixture is null) throw new InvalidOperationException("Expected a capture fixture");
        BeginAgentTurn(id, HostSessions[id].Instance, turn);
        AgentStatus(State.Sessions[id], HostSessions[id].Instance, "busy");
    }

    internal void CheckAgentDisconnect(string id)
    {
        if (Fixture is null) throw new InvalidOperationException("Expected a capture fixture");
        const string terminal = "unrelated-pty";
        HostSessions[terminal] = new HostSession(terminal, 3, 42, null, null, null);
        foreach (var instance in new[] { 1, 2 })
        {
            HostSessions[id] = new HostSession(id, instance, 0, null, null, null);
            var turn = new AgentSubmission();
            CaptureSubmit(id, turn);
            if (instance == 2) AgentStatus(State.Sessions[id], instance, "waiting");
            CaptureDone(id, instance - 1, null, null);
            if (!turn.Pending || StatusOf(id) != (instance == 1 ? "busy" : "waiting"))
                throw new InvalidOperationException("Late event retired the new agent instance.");
            DisconnectPrimaryAgents();
            CaptureDone(id, instance, null, null);
            if (turn.Pending || StatusOf(id) != "ended" || HostStatus.ContainsKey(id) || HostSessions.ContainsKey(id) ||
                !HostSessions.ContainsKey(terminal) || !AgentPreview(id).Contains("disconnected", StringComparison.Ordinal))
                throw new InvalidOperationException("Disconnected agent retained live state or affected a terminal.");
        }
    }

    internal Task<bool> CaptureQueuedSend(string id)
    {
        if (Fixture is null) throw new InvalidOperationException("Expected a capture fixture");
        languageOffers[(id, HostSessions[id].Instance)] = (() => { }, new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously));
        return WaitForAgentOfferAsync(id);
    }

    internal void CaptureDone(string id, int instance, string? error, string? local)
    {
        if (Fixture is null) throw new InvalidOperationException("Expected a capture fixture");
        HostEventReceived(new JsonObject
        {
            ["type"] = "agent", ["sessionId"] = id, ["instance"] = instance,
            ["data"] = new JsonObject { ["kind"] = "done", ["error"] = error, ["local"] = local },
        });
    }
}

sealed partial class ChatView
{
    async Task CheckAgentTurnsAsync()
    {
        var shell = new ShellController { Fixture = VisualFixture.Parse("{}", "", 0) };
        const string id = "capture-agent";
        shell.State.Sessions[id] = new SessionRecord { Id = id, Launch = new LaunchOptions { UseRustAgent = true } };
        shell.HostSessions[id] = new HostSession(id, 1, 0, null, null, null);
        void Expect(string? text)
        {
            RefreshPreview(); // the normal view tick, including when there was no transcript write
            if (text is null ? pendingView is not null || pending.Count != 0 :
                pendingView is null || pending.Count != 1 || pending[0].Text != text)
                throw new InvalidOperationException($"Wrong waiting row; expected {text ?? "none"}.");
        }
        void Begin(string text, AgentSubmission turn)
        {
            shell.CaptureSubmit(id, turn);
            Sent(text, 0, turn);
            Expect(text);
        }
        void End(string? error = null, string? local = null, int instance = 1) =>
            shell.CaptureDone(id, instance, error, local);

        Begin("/my-skill status", new());
        model.Append(["""{"type":"user","uuid":"expanded","message":{"content":"expanded instructions"}}"""]);
        ShowPending(false);
        Expect("/my-skill status");
        End();
        Expect(null);
        Begin("/unknown", new());
        End("Unknown command");
        Expect(null);
        Begin("hook input", new());
        model.Append(["""{"type":"user","uuid":"hook","message":{"content":"hook input with context"}}"""]);
        ShowPending(false);
        Expect("hook input");
        End("Provider failed");
        Expect(null);
        Begin("literal", new());
        model.Append(["""{"type":"user","uuid":"echo","message":{"content":"literal"}}"""]);
        ShowPending(false);
        Expect(null);
        End();

        // The second send is waiting for admission. Its turn starts after done but before
        // the next view tick, so checking only the session's current status would be wrong.
        Begin("earlier", new());
        var queued = new AgentSubmission();
        var ready = shell.CaptureQueuedSend(id);
        if (ready.IsCompleted) throw new InvalidOperationException("Send bypassed the active offer.");
        End();
        if (!await ready) throw new InvalidOperationException("Queued send lost on completion.");
        Begin("queued", queued);
        End(instance: 0);
        Expect("queued");
        End();
        Expect(null);
        Begin("/status", new());
        End(local: "result");
        Expect(null);
        foreach (var command in new[]
        {
            "/plan", "/plan open", "/plan describe work", "/plan leave", "/clear",
            "/status", "/model", "/effort", "/context", "/skills", "/commands",
            "/models", "/tasks", "/todos", "/usage", "/compact", "/repomap", "/export log.md", "/goal clear", "/goal work",
        })
        {
            var fast = new AgentSubmission();
            shell.CaptureSubmit(id, fast);
            End(local: "result");
            Sent(command, 0, fast); // completion beat the acknowledgement
            Expect(null);
        }
        foreach (var control in new[] { "/jobs", "/model example", "/effort high" })
        {
            Sent(control, 0, new AgentSubmission()); // handled without agent.submit
            Expect(null);
        }
        shell.CheckAgentDisconnect(id);
    }

    // --diag-capture only. Drive the same pending rows and preview controls as the agent composer.
    async Task CheckInterviewsAsync(string dir)
    {
        await CheckAgentTurnsAsync();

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
