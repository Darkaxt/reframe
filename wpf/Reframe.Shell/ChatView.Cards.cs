using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What stands above the message box: the session waiting for you, a failure, a message that did not arrive, the agent's
/// checklist. And the messages on their way, at the end of the conversation.</summary>
sealed partial class ChatView
{
    readonly StackPanel cards = new() { Margin = new Thickness(16, 0, 28, 0) };
    readonly RowList cardList;
    // Failures you put away, by their row: until Reframe closes.
    static readonly HashSet<string> dismissed = [];
    IReadOnlyList<string> missing = [];

    void DrawCards()
    {
        var draft = thread.Drafts.Of(thread.Id);
        var list = new List<RowList.Row>();
        if (thread.Status() == "waiting") list.Add(new("waiting", null, WaitingCard));
        if (Failure() is { } failed && !dismissed.Contains(failed.Key)) list.Add(new("error:" + failed.Key, failed.Text, () => ErrorCard(failed)));
        foreach (var message in draft.Waiting.Where(w => w.State is WaitingState.NotWritten or WaitingState.Uncertain))
            list.Add(new("send:" + message.Id, (message.State, message.Error), () => SendCard(message)));
        if (missing.Count > 0)
            list.Add(new("missing", string.Join('\n', missing), () =>
                Card("\uE7BA", "warnBrush", missing.Count == 1 ? "A file you added is not there any more" : "Files you added are not there any more", string.Join("\n", missing), null)));
        if (steps.Count > 0)
            list.Add(new("tasks", string.Join('\n', steps), () =>
            {
                var row = new FoldRow(this, "tasks", () => null, "\uE9D5");
                LabelTasks(row);
                return new Border { Margin = new Thickness(0, 4, 0, 0), Padding = new Thickness(12, 0, 12, 0), Child = row };
            }, view => LabelTasks((FoldRow)((Border)view).Child)));
        cardList.Show(list);
        DrawWaiting(draft);
    }

    /// <summary>The failure the conversation ends with, if it does.</summary>
    AssistantTextItem? Failure() =>
        attached && !working && turns.Count > 0 && turns[^1] is { Answer.Count: 0, After.Count: 0, Steps: [.., AssistantTextItem { Error: not null } last] } ? last : null;

    /// <summary>An icon, a title, what it means, the raw text on demand, and what can be done.</summary>
    Border Card(string glyph, string brush, string title, string text, string? raw, params Button[] actions)
    {
        var icon = Glyph(glyph, B(brush), 15);
        icon.Width = 28;
        icon.VerticalAlignment = VerticalAlignment.Top;
        icon.Margin = new Thickness(0, 5, 0, 0);
        var heading = Text(title, "textBrush", "Text13", wrap: true);
        heading.FontWeight = FontWeights.SemiBold;
        heading.Margin = new Thickness(0, 3, 0, 0);
        var body = new StackPanel { Children = { heading } };
        if (text.Length > 0)
        {
            var words = Markdown(text);
            words.Margin = new Thickness(0, 2, 8, 2);
            words.MaxHeight = 160;
            body.Children.Add(words);
        }
        if (raw is not null && raw != text) body.Children.Add(Fold("raw:" + raw.GetHashCode(), "What the provider sent", () => new ScrollViewer { MaxHeight = 200, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = Framed(Long(raw, MostInput)) }));
        if (actions.Length > 0)
        {
            var row = new WrapPanel { Margin = new Thickness(-8, 2, 0, 0) };
            foreach (var action in actions) row.Children.Add(action);
            body.Children.Add(row);
        }
        DockPanel.SetDock(icon, Dock.Left);
        var card = new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B(brush), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(10), Padding = new Thickness(12, 5, 8, 7),
            Margin = new Thickness(0, 4, 0, 0), Child = new DockPanel { Children = { icon, body } },
        };
        AutomationProperties.SetLiveSetting(heading, AutomationLiveSetting.Polite);
        return card;
    }

    Border WaitingCard() => Card("\uE8BD", "accentBrush", "The session is waiting for you in the terminal", "A permission prompt or a question: it is answered there.", null,
        Word("Open the terminal", thread.ShowTerminal, brush: "textBrush"));

    Border ErrorCard(AssistantTextItem item)
    {
        var error = ChatError.From(item.Error!, item.Text);
        var dismiss = Word("Dismiss", () =>
        {
            dismissed.Add(item.Key);
            DrawCards();
        }, "Dismiss: it stays in the conversation");
        var text = error.Until is { } until ? $"{error.Message}\n\nIt ends: {until}" : error.Message;
        return Card(error.Limit ? "\uE7BA" : "\uE783", error.Limit ? "warnBrush" : "dangerBrush", error.Title, "Your last message was not answered. " + text, error.Raw, dismiss);
    }

    /// <summary>A message that was not written can be sent again. One that may have arrived is never sent again from here.</summary>
    Border SendCard(WaitingMessage message)
    {
        void Settle(bool back)
        {
            thread.Drafts.Settle(thread.Id, message.Id, back);
            if (back) input.Focus();
        }
        var text = Start(message.Text);
        if (message.State == WaitingState.NotWritten)
            return Card("\uE783", "dangerBrush", "Not sent", $"“{text}”" + (message.Error is { } why ? "\n\n" + why : ""), null,
                Word("Try again", () =>
                {
                    if (!thread.Send(message.Text)) Tell(NotNow);
                }, brush: "textBrush"),
                Word("Put back in the box", () => Settle(true)), Word("Remove", () => Settle(false)));
        return Card("\uE7BA", "warnBrush", "This message may not have arrived", $"“{text}”\n\nThe session has not recorded it. Look in the terminal before you send it again.", null,
            Word("Open the terminal", thread.ShowTerminal, brush: "textBrush"), Word("Put back in the box", () => Settle(true)), Word("It arrived", () => Settle(false)));
    }

    // ---------- on their way ----------

    /// <summary>The messages the transcript does not show yet, dimmed, each with what is known of it.</summary>
    void DrawWaiting(ChatDraft draft)
    {
        var list = draft.Waiting.Select(w => new RowList.Row(w.Id, w.State, () => Waiting(w.Text, w.State switch
        {
            WaitingState.Writing => "Sending…", WaitingState.Queued => "The session takes it after its current step", WaitingState.Uncertain => "May not have arrived",
            WaitingState.NotWritten => "Not sent", _ => "Waiting for the session…",
        }))).ToList();
        if (attached)
        {
            // Typed in the terminal while it worked: only the client's queue has those.
            List<string> known = [.. draft.Waiting.Select(w => w.Text)];
            foreach (var (queued, n) in model.Queued.Select((q, n) => (q, n)))
            {
                if (known.FindIndex(k => ChatDrafts.Same(k, queued.Text)) is >= 0 and var at) known.RemoveAt(at);
                else if (InjectedMessage.Parse(queued.Text) is null) list.Add(new($"queued:{queued.Timestamp}:{n}", null, () => Waiting(queued.Text, "The session takes it after its current step")));
            }
        }
        waitingList.Show(list);
    }

    FrameworkElement Waiting(string text, string state)
    {
        var body = Markdown(text, mine: true);
        body.MaxHeight = 96;
        AutomationProperties.SetName(body, "You: " + state);
        var word = Text(state);
        word.HorizontalAlignment = HorizontalAlignment.Right;
        word.Margin = new Thickness(0, 4, 4, 0);
        var bubble = Bubble(body);
        bubble.Opacity = 0.6;
        return new StackPanel { Margin = new Thickness(60, 12, 16, 8), Children = { bubble, word } };
    }

    /// <summary>The conversation's records confirm what was sent.</summary>
    void Confirm()
    {
        if (!thread.Drafts.AnyWaiting(thread.Id)) return;
        thread.Drafts.Seen(thread.Id, thread.Conversation(), ChatDrafts.RecordsOf(model.Items), model.Queued.Select(q => q.Text));
    }

    /// <summary>Of the files added to the message, those that are gone. Nothing on a network or in WSL is looked for.</summary>
    async void FindMissingFiles()
    {
        var files = thread.Drafts.Of(thread.Id).Files.Where(f => LocalFile.Of(f, thread.Folder()).Kind == PathKind.Local).ToList();
        IReadOnlyList<string> gone = files.Count == 0 ? [] : await Task.Run(() => files.FindAll(f => !File.Exists(f) && !Directory.Exists(f)));
        if (gone.SequenceEqual(missing)) return;
        missing = gone;
        DrawCards();
    }

    // ---------- the agent's checklist ----------

    // The whole conversation is read for it, one view at a time.
    static readonly SemaphoreSlim reading = new(1);
    Checklist checklist = new();
    long checklistAt;
    bool readingList;
    IReadOnlyList<ChecklistStep> steps = [];

    /// <summary>Another conversation, or the transcript written anew: its list is read from the start.</summary>
    void NewList() => (checklist, checklistAt, steps) = (new Checklist(), 0, []);

    async void ReadList(string file)
    {
        if (readingList || !IsVisible || thread.Gemini) return;
        readingList = true;
        try
        {
            while (true)
            {
                var (list, from) = (checklist, checklistAt);
                await reading.WaitAsync();
                long end;
                IReadOnlyList<ChecklistStep> now;
                try
                {
                    (end, now) = await Task.Run(() =>
                    {
                        var to = TranscriptReader.Scan(file, from, long.MaxValue, (_, line) => list.Line(line));
                        return (to, list.Steps);
                    });
                }
                finally
                {
                    reading.Release();
                }
                // Meanwhile it became another conversation: what was read is that one's no more.
                if (path != file) return;
                if (!ReferenceEquals(list, checklist)) continue;
                checklistAt = end;
                if (now.SequenceEqual(steps)) return;
                steps = now;
                DrawCards();
                return;
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        finally
        {
            readingList = false;
        }
    }

    void LabelTasks(FoldRow row)
    {
        var done = steps.Count(s => s.State == StepState.Done);
        var now = steps.FirstOrDefault(s => s.State == StepState.Running);
        row.Label(done == steps.Count ? $"All done · {done} of {steps.Count}" : $"{done} of {steps.Count} done" + (now is null ? "" : " · " + now.Doing));
        row.Body = () =>
        {
            var list = new StackPanel { Margin = new Thickness(24, 0, 0, 8) };
            foreach (var step in steps)
            {
                var (glyph, word) = step.State switch { StepState.Done => ("\uE73E", "Done"), StepState.Running => ("\uE768", "Now"), _ => ("\uEA3A", "To do") };
                var icon = Glyph(glyph, step.State == StepState.Running ? B("textBrush") : null, 12);
                icon.Width = 22;
                var state = Text(word + (step.Took is { } took ? " · " + Span(took) : ""));
                state.Margin = new Thickness(12, 0, 0, 0);
                DockPanel.SetDock(state, Dock.Right);
                var text = Text(step.Text, step.State == StepState.Pending ? "mutedBrush" : "textBrush");
                text.ToolTip = step.Text;
                list.Children.Add(new DockPanel { Margin = new Thickness(0, 3, 0, 3), Children = { icon, state, text } });
            }
            return new ScrollViewer { MaxHeight = 220, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = list };
        };
        row.Draw();
    }
}
