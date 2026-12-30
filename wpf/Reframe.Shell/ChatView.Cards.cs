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
    readonly StackPanel cards = new() { Margin = new Thickness(16, 0, 31, 0) };
    readonly RowList cardList;
    // Failures you put away, by their thread, conversation and row: until Reframe closes.
    static readonly HashSet<(string Thread, string Conversation, string Row)> dismissed = [];
    IReadOnlyList<string> missing = [], lookedFor = [];

    (string, string, string) EventOf(string row) => (thread.Id, pathFor ?? thread.Conversation(), row);

    Button Dismiss(string row, string tip) => Word("Dismiss", () =>
    {
        dismissed.Add(EventOf(row));
        DrawCards();
    }, tip);

    void DrawCards()
    {
        var draft = thread.Drafts.Of(thread.Id);
        var list = new List<RowList.Row>();
        if (thread.Status() == "waiting") list.Add(new("waiting", null, WaitingCard));
        if (thread.Pause() is { State: not PauseState.Resumed } pause) list.Add(new("pause", pause.Text, () => PauseCard(pause)));
        if (thread.Wait() is { } wait && thread.Status() is "idle" or "background" or "ended")
        {
            var waits = thread.Waits();
            list.Add(new("wait", (wait.Line(DateTimeOffset.Now), wait.Monitors, string.Join(' ', waits.Select(w => $"{w.Id}:{w.UpdatedAt}"))), () => WaitCard(wait, waits)));
        }
        if (thread.Drafts.Unsaved(thread.Id))
            list.Add(new("unsaved", null, () => Card("\uE7BA", "warnBrush", "What you write here is not saved yet", "It could not be written to the disk. Reframe keeps trying; until then it is lost when Reframe closes.", null)));
        if (Failure() is { } failed && !dismissed.Contains(EventOf(failed.Key))) list.Add(new("error:" + failed.Key, failed.Text, () => ErrorCard(failed)));
        foreach (var message in draft.Waiting.Where(w => w.State is WaitingState.NotWritten or WaitingState.Uncertain && !dismissed.Contains(EventOf(w.Id))))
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
    Border Card(string glyph, string brush, string title, string text, (string Name, string Text)? raw, params Button[] actions)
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
            words.Margin = new Thickness(-Inset, 2, 8 - Inset, 2);
            words.MaxHeight = 160;
            body.Children.Add(words);
        }
        if (raw is { } more && more.Text != text)
            body.Children.Add(Fold("raw:" + more.Text.GetHashCode(), more.Name, () => new ScrollViewer { MaxHeight = 200, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = Framed(Long(more.Text, MostInput)) }));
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

    Border PauseCard(PauseDisplay pause) => Card(pause.State == PauseState.Continuing ? "\uE768" : "\uE769", "mutedBrush", pause.Text,
        "Messages and task runs for it wait until it continues. What you send yourself continues it.", null,
        Word("Continue", () =>
        {
            if (!thread.Continue()) Tell("Not continued: Reframe is not connected to its sessions, or the thread goes on already.");
        }, brush: "textBrush"));

    Border WaitCard(WaitDisplay wait, IReadOnlyList<ScheduledTask> waits) => wait.Monitors
        ? Card("\uE121", "mutedBrush", wait.Line(DateTimeOffset.Now), "Reframe looks once a minute and tells the thread how it ended. Stopping the wait leaves the work itself alone.", null,
            Word("Stop waiting", () => thread.StopWaits(waits), brush: "textBrush"))
        : Card("\uE121", "mutedBrush", wait.Line(DateTimeOffset.Now), "It goes on by itself then.", null);

    Border ErrorCard(AssistantTextItem item)
    {
        var error = ChatError.From(item.Error!, item.Text);
        var text = error.Until is { } until ? $"{error.Message}\n\nIt ends: {until}" : error.Message;
        return Card(error.Limit ? "\uE7BA" : "\uE783", error.Limit ? "warnBrush" : "dangerBrush", error.Title, "Your last message was not answered. " + text, ("What the provider sent", error.Raw), Dismiss(item.Key, "Dismiss: it stays in the conversation"));
    }

    /// <summary>A message that was not written can be sent again. One that may have arrived is never sent again from here.</summary>
    Border SendCard(WaitingMessage message)
    {
        void Settle(bool back)
        {
            Here();
            thread.Drafts.Settle(thread.Id, message.Id, back, Sent(), thread.Conversation());
            if (back) input.Focus();
        }
        var text = Quoted(message);
        var dismiss = Dismiss(message.Id, "Dismiss: the message stays at the end of the conversation");
        (string, string)? raw = message.Error is { } error && error != Start(error) ? ("The whole error", error) : null;
        if (message.State == WaitingState.NotWritten)
            return Card("\uE783", "dangerBrush", "Not sent", text + (message.Error is { } why ? "\n\n" + Start(why) : ""), raw,
                Word("Try again", () =>
                {
                    if (!thread.Send(message.Text, message.Images)) Tell(NotNow);
                }, brush: "textBrush"),
                Word("Put back in the box", () => Settle(true)), Word("Remove", () => Settle(false)), dismiss);
        return Card("\uE7BA", "warnBrush", "This message may not have arrived", $"{text}\n\nThe session has not recorded it. Look in the terminal before you send it again." + (message.Error is { } broke ? "\n\n" + Start(broke) : ""), raw,
            Word("Open the terminal", thread.ShowTerminal, brush: "textBrush"), Word("Put back in the box", () => Settle(true)), Word("It arrived", () => Settle(false)), dismiss);
    }

    // ---------- on their way ----------

    /// <summary>The messages the transcript does not show yet, dimmed, each with what is known of it.</summary>
    void DrawWaiting(ChatDraft draft)
    {
        var list = draft.Waiting.Select(w => new RowList.Row(w.Id, (w.State, dismissed.Contains(EventOf(w.Id))), () => Waiting(w.Text, w.State switch
        {
            WaitingState.Writing => "Sending…", WaitingState.Queued => "The session takes it after its current step", WaitingState.Uncertain => "May not have arrived",
            WaitingState.NotWritten => "Not sent", _ => "Waiting for the session…",
        }, dismissed.Contains(EventOf(w.Id)) ? w.Id : null, w.Images))).ToList();
        if (attached)
        {
            // Typed in the terminal while it worked: only the client's queue has those.
            List<WaitingMessage> known = [.. draft.Waiting];
            foreach (var (queued, n) in model.Queued.Select((q, n) => (q, n)))
            {
                if (known.FindIndex(k => ChatDrafts.Same(k, queued.Text)) is >= 0 and var at) known.RemoveAt(at);
                else if (InjectedMessage.Parse(queued.Text) is null) list.Add(new($"queued:{queued.Timestamp}:{n}", null, () => Waiting(queued.Text, "The session takes it after its current step")));
            }
        }
        waitingList.Show(list);
    }

    /// <param name="putAway">Its row, when its card was dismissed: the words bring it back.</param>
    FrameworkElement Waiting(string text, string state, string? putAway = null, IReadOnlyList<string>? images = null)
    {
        FrameworkElement body = text.Length > 0 || images is not { Count: > 0 } ? Hugging(PastedText.Plain(text)) : new StackPanel();
        body.MaxHeight = 96;
        AutomationProperties.SetName(body, "You: " + state);
        FrameworkElement word = putAway is null ? Text(state) : Word(state + " · what to do", () =>
        {
            dismissed.Remove(EventOf(putAway));
            DrawCards();
        });
        word.HorizontalAlignment = HorizontalAlignment.Right;
        word.Margin = new Thickness(0, 4, 4, 0);
        var bubble = Bubble(images is { Count: > 0 } ? WithPictures(images, body) : body);
        bubble.Opacity = 0.6;
        return new StackPanel { Margin = new Thickness(60, 12, 0, 8), Children = { bubble, word } };
    }

    /// <summary>The conversation's records confirm what was sent.</summary>
    void Confirm()
    {
        if (!thread.Drafts.AnyWaiting(thread.Id)) return;
        thread.Drafts.Seen(thread.Id, pathFor ?? thread.Conversation(), ChatDrafts.RecordsOf(model.Items), model.Queued);
    }

    /// <summary>Of the files added to the message, those that are gone. Nothing on a network or in WSL is looked for.</summary>
    /// <param name="again">Also when the message has the files it had at the last look.</param>
    async void FindMissingFiles(bool again)
    {
        List<string> files = [.. thread.Drafts.Of(thread.Id).Files, .. thread.Drafts.Of(thread.Id).Images];
        if (!again && files.SequenceEqual(lookedFor)) return;
        lookedFor = files;
        var local = files.FindAll(f => FileOf(f).Kind == PathKind.Local);
        IReadOnlyList<string> gone = local.Count == 0 ? [] : await Task.Run(() => local.FindAll(f => !File.Exists(f) && !Directory.Exists(f)));
        // Files were added or taken out meanwhile: that look tells.
        if (!ReferenceEquals(lookedFor, files) || gone.SequenceEqual(missing)) return;
        missing = gone;
        ShowPictures();
        DrawCards();
    }

    // ---------- the agent's checklist ----------

    // The whole conversation is read for it, one view at a time.
    static readonly SemaphoreSlim reading = new(1);
    Checklist checklist = new();
    long checklistAt, listLength = -1;
    bool readingList, listWanted;
    IReadOnlyList<ChecklistStep> steps = [];

    /// <summary>Another conversation, or the transcript written anew: its list is read from the start.</summary>
    void NewList() => (checklist, checklistAt, listLength, steps) = (new Checklist(), 0, -1, []);

    /// <summary>The transcript grew: the list may have changed, whatever part of the conversation is shown.</summary>
    void WatchList(string file)
    {
        if (!IsVisible || thread.Gemini) return;
        long length;
        try { length = TranscriptHistory.Length(file); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return; }
        if (length == listLength) return;
        if (length < checklistAt) NewList();
        listLength = length;
        ReadList();
    }

    async void ReadList()
    {
        listWanted = true;
        // The one that reads looks again before it ends.
        if (readingList) return;
        readingList = true;
        try
        {
            while (listWanted && path is { } file)
            {
                listWanted = false;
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
                // Meanwhile it became another conversation, or was written anew: what was read is that one's no more.
                if (path != file || !ReferenceEquals(list, checklist))
                {
                    listWanted = true;
                    continue;
                }
                checklistAt = end;
                if (now.SequenceEqual(steps)) continue;
                steps = now;
                DrawCards();
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // What was read of it counts twice otherwise.
            NewList();
        }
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
