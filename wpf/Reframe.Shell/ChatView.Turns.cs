using System.Globalization;
using System.Runtime.CompilerServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The rows of the conversation. Every turn, step and call keeps its element while it does not change, so a selection
/// in one survives whatever happens to the others.</summary>
sealed partial class ChatView
{
    // One tint and one icon per kind of event: commands green, reading and searching blue, edits amber, agents purple.
    static readonly Brush CommandTint = Tint(0xFF, 0x7E, 0xC6, 0x99), ReadTint = Tint(0xFF, 0x6C, 0xB6, 0xFF), EditTint = Tint(0xFF, 0xE3, 0xB3, 0x41), AgentTint = Tint(0xFF, 0xB3, 0x92, 0xF0);
    static readonly Brush RemovedLine = Tint(0x30, 0xF8, 0x51, 0x49), AddedLine = Tint(0x30, 0x3F, 0xB9, 0x50), RemovedText = Tint(0xFF, 0xF8, 0x51, 0x49), AddedText = Tint(0xFF, 0x3F, 0xB9, 0x50);
    const int MostInput = 20_000;

    void DrawTurns()
    {
        var last = attached ? turns.Count - 1 : -1;
        turnList.Show([.. turns.Select((turn, n) => new RowList.Row(turn.Key, LookOf(turn, n == last, n == last && going), () => new TurnView(this, turn, n == last, n == last && going),
            view => ((TurnView)view).Show(turn, n == last, n == last && going)))]);
        ShowWorking();
    }

    /// <summary>Changes when anything the turn shows does: its rows are told apart by the objects the model has for them.</summary>
    static int LookOf(ChatTurn turn, bool last, bool live)
    {
        var hash = new HashCode();
        hash.Add((last, live, turn.Interrupted, turn.WentOn));
        void Add(IEnumerable<ChatItem> items)
        {
            foreach (var item in items)
                if (item is not ToolGroupItem group) hash.Add(RuntimeHelpers.GetHashCode(item));
                else
                    foreach (var call in group.Calls) hash.Add((RuntimeHelpers.GetHashCode(call), call.Revision));
            hash.Add(-1);
        }
        if (turn.Ask is { } ask) hash.Add(RuntimeHelpers.GetHashCode(ask));
        Add(turn.Steps);
        Add(turn.Answer);
        Add(turn.After);
        return hash.ToHashCode();
    }

    /// <summary>One turn: your message, its steps (folded once another turn follows), and its answer.</summary>
    sealed class TurnView : StackPanel
    {
        readonly ChatView chat;
        readonly ContentPresenter ask = new();
        readonly FoldRow head;
        readonly StackPanel steps = new();
        readonly StackPanel answer = new() { Background = Brushes.Transparent };
        readonly RowList stepList, answerList;
        UserMessageItem? asked;
        bool folded;
        (ChatTurn Turn, bool Last, bool Live) shown;

        public TurnView(ChatView chat, ChatTurn turn, bool last, bool live)
        {
            this.chat = chat;
            (stepList, answerList) = (new RowList(steps), new RowList(answer));
            head = new FoldRow(chat, "turn:" + turn.Key, () => null);
            head.Toggled += () => Show(shown.Turn, shown.Last, shown.Live);
            foreach (var part in new UIElement[] { ask, head, steps, answer }) Children.Add(part);
            Show(turn, last, live);
        }

        public void Show(ChatTurn turn, bool last, bool live)
        {
            shown = (turn, last, live);
            SetValue(EndedProperty, !live);
            if (turn.Ask is { } message)
            {
                // Read again it is another object that says the same.
                if (asked is not { } was || (was.Text, was.Timestamp, was.Uuid) != (message.Text, message.Timestamp, message.Uuid) || !was.Images.SequenceEqual(message.Images)) ask.Content = chat.Ask(message);
                asked = message;
            }
            var fold = !last && turn.Steps.Count > 0;
            // The turn ends under your hands: what you selected or typed in stays open.
            if (fold && !folded && steps.Children.Count > 0 && InHand(steps)) chat.open.TryAdd("turn:" + turn.Key, true);
            folded = fold;
            head.Visibility = fold ? Visibility.Visible : Visibility.Collapsed;
            if (fold)
            {
                head.Label("Worked" + Duration(turn));
                head.Draw();
            }
            var openSteps = !fold || head.IsOpen;
            List<RowList.Row> above = openSteps ? [.. turn.Steps.Select((step, n) => chat.StepRow(step, live && n == turn.Steps.Count - 1 && turn.Answer.Count == 0))] : [];
            var below = chat.AnswerRows(turn, last, live, openSteps, answer);
            // What moves from one part to the other (prose a step follows now) moves as it is.
            var pool = new Dictionary<string, (object? Look, FrameworkElement Element)>();
            stepList.Release([.. above.Select(r => r.Key)], pool);
            answerList.Release([.. below.Select(r => r.Key)], pool);
            stepList.Show(above, pool);
            answerList.Show(below, pool);
        }

        static string Duration(ChatTurn turn)
        {
            var times = turn.Steps.Concat(turn.Answer).Select(i => At(i.Timestamp)).OfType<DateTimeOffset>().ToList();
            if (At(turn.Ask?.Timestamp) is { } from) times.Add(from);
            return times.Count < 2 ? "" : " for " + Span(times.Max() - times.Min());
        }
    }

    // ---------- the answer's part ----------

    List<RowList.Row> AnswerRows(ChatTurn turn, bool last, bool live, bool openSteps, Panel host)
    {
        var list = new List<RowList.Row>();
        // The work is folded away and there is no answer: what failed in it stays in sight.
        if (!openSteps && turn.Answer.Count == 0)
        {
            list.AddRange(turn.Calls.Where(c => c.IsError).Select(c => CallRow(c, "failed:")));
            if (turn.Steps.OfType<AssistantTextItem>().LastOrDefault(a => a.Error is not null) is { } error) list.Add(ErrorRow(error, "failed:"));
        }
        list.AddRange(turn.Answer.Select(ProseRow));
        if (turn.Interrupted) list.Add(new("interrupted", null, () => IconLine("\uE71A", "Interrupted")));
        else if (!live && turn.Answer.Count == 0 && !turn.WentOn && turn.Steps is not [.., AssistantTextItem { Error: not null }]
            && (turn.Ask is { } ask ? ClientCommand.Parse(ask.Text) is null && (turn.Steps.Count > 0 || InjectedMessage.Parse(ask.Text) is not { Body: "" }) : turn.Calls.Any()))
            list.Add(new("unanswered", null, () => IconLine("\uE783", "Ended without an answer")));
        if (live) return list;
        if (turn.Answer.Count > 0)
        {
            var (at, uuid, text) = (turn.Answer[^1].Timestamp, turn.Answer[^1].Uuid, string.Join("\n\n", turn.Answer.Select(a => a.Text)));
            list.Add(new("actions", (at, uuid, text), () => Actions(host, at, uuid, () => text, false)));
        }
        var files = new List<string>();
        var counts = new Dictionary<string, (int Added, int Removed)>();
        foreach (var call in turn.Calls.Where(c => c.Succeeded && c.Name is "Edit" or "Write" or "MultiEdit" or "NotebookEdit"))
        {
            if (!files.Contains(call.Target)) files.Add(call.Target);
            var (added, removed) = counts.GetValueOrDefault(call.Target);
            counts[call.Target] = (added + call.Added, removed + call.Removed);
        }
        if (files.Count > 0) list.Add(new("files", string.Join('\n', files.Select(f => f + counts[f])), () => FilesCard(files, "turnfiles:" + turn.Key, counts)));
        list.AddRange(turn.After.Select(item => StepRow(item, false)));
        return list;
    }

    RowList.Row ProseRow(AssistantTextItem item) => new("says:" + item.Key, item.Text, () =>
    {
        var name = Said(thread.Provider() switch { "gemini" => "Gemini", "anthropic" => "Claude", _ => "ChatGPT" }, item.Timestamp);
        var text = Markdown(item.Text);
        AutomationProperties.SetName(text, name);
        return new Message(name) { Margin = new Thickness(0, 6, 0, 6), Children = { text } };
    });

    /// <summary>"You, 14:05": how a screen reader names a message.</summary>
    static string Said(string who, string? timestamp) => At(timestamp) is { } at ? $"{who}, {at.LocalDateTime.ToString("t", CultureInfo.CurrentCulture)}" : who;

    /// <summary>The row under a message: its time, Copy and Fork. Its room is always there; it shows while the pointer is over
    /// the message or the focus anywhere in it.</summary>
    FrameworkElement Actions(FrameworkElement host, string? timestamp, string? uuid, Func<string> text, bool mine)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Height = 26, Opacity = 0, HorizontalAlignment = mine ? HorizontalAlignment.Right : HorizontalAlignment.Left };
        if (At(timestamp) is { } at)
        {
            var local = at.LocalDateTime;
            var time = Text(local.ToString(local.Date == DateTime.Today ? "t" : "ddd d MMM HH:mm", CultureInfo.CurrentCulture));
            time.ToolTip = local.ToString("F", CultureInfo.CurrentCulture);
            time.Margin = new Thickness(0, 0, 8, 0);
            row.Children.Add(time);
        }
        row.Children.Add(CopyButton(text, "Copy the message"));
        if (uuid is not null && !thread.Gemini)
            row.Children.Add(Word("Fork", () => thread.Fork(uuid, mine), mine ? "Fork a new thread from before this message, with the message in its box" : "Fork a new thread from here"));
        void Reveal() => row.Opacity = host.IsMouseOver || host.IsKeyboardFocusWithin ? 1 : 0;
        void Moved(object sender, System.Windows.Input.MouseEventArgs e) => Reveal();
        void Focused(object sender, DependencyPropertyChangedEventArgs e) => Reveal();
        // The answer's panel outlives the row: it lets go of a row that was replaced.
        row.Loaded += (_, _) =>
        {
            host.MouseEnter -= Moved;
            host.MouseLeave -= Moved;
            host.IsKeyboardFocusWithinChanged -= Focused;
            host.MouseEnter += Moved;
            host.MouseLeave += Moved;
            host.IsKeyboardFocusWithinChanged += Focused;
            Reveal();
        };
        row.Unloaded += (_, _) =>
        {
            host.MouseEnter -= Moved;
            host.MouseLeave -= Moved;
            host.IsKeyboardFocusWithinChanged -= Focused;
        };
        return row;
    }

    // ---------- your messages ----------

    FrameworkElement Ask(UserMessageItem user)
    {
        var injected = InjectedMessage.Parse(user.Text);
        var column = new Message(Said(injected?.Title ?? "You", user.Timestamp)) { Margin = new Thickness(60, 12, 0, 6), Background = Brushes.Transparent };
        if (injected is not null)
        {
            if (injected.Body.Length == 0) return Line("↩ " + injected.Title);
            return Injected(column, user, injected);
        }
        var command = ClientCommand.Parse(user.Text);
        // A picture's mark stands for the picture shown with it.
        var text = command?.Text ?? string.Join("\n", user.Text.Split('\n').Where(l => l != "[image]" && !(user.Images.Count > 0 && l.Trim() is var mark && mark.StartsWith("[Image #", StringComparison.Ordinal) && mark.IndexOf(']') == mark.Length - 1))).Trim();
        var inner = new StackPanel();
        foreach (var picture in user.Images) inner.Children.Add(PictureOf(picture, 260, "Picture in your message"));
        var plain = command is not null ? text : PastedText.Plain(text);
        if (text.Length > 0)
        {
            var pieces = command is not null ? [new PastedPiece(text, false)] : PastedText.Split(text);
            var hasPasted = pieces.Any(p => p.IsPasted);
            if (!hasPasted)
            {
                var body = command is not null ? Long(text, MostInput, "textBrush") : Hugging(text);
                AutomationProperties.SetName(body, Said("You", user.Timestamp));
                inner.Children.Add(body);
                if (text.Length > 420 || text.Count(c => c == '\n') > 5) inner.Children.Add(ShowMore(body, "more:" + user.Key));
            }
            else
            {
                for (var i = 0; i < pieces.Count; i++)
                {
                    var piece = pieces[i];
                    if (piece.IsPasted)
                    {
                        inner.Children.Add(PastedCard(user.Key, i, piece.Text));
                        continue;
                    }
                    var words = piece.Text.Trim('\r', '\n');
                    if (words.Length == 0) continue;
                    var body = Hugging(words);
                    AutomationProperties.SetName(body, Said("You", user.Timestamp));
                    inner.Children.Add(body);
                    if (words.Length > 420 || words.Count(c => c == '\n') > 5) inner.Children.Add(ShowMore(body, $"more:{user.Key}:{i}"));
                }
            }
        }
        column.Children.Add(Bubble(inner));
        column.Children.Add(Actions(column, user.Timestamp, user.Uuid, () => plain, true));
        return column;
    }

    Border PastedCard(string userKey, int index, string content)
    {
        var lines = PastedText.LineCount(content);
        var title = lines == 1 ? "Pasted text · 1 line" : $"Pasted text · {lines:N0} lines";
        var preview = Start(content);
        var row = new FoldRow(this, $"pasted:{userKey}:{index}", () => Framed(Long(content, MostInput, "textBrush")), "\uE77F");
        row.Label(preview.Length > 0 ? $"{title} · {preview}" : title);
        return new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8),
            Padding = new Thickness(10, 4, 10, 4), Margin = new Thickness(0, 4, 0, 4), Child = row,
        };
    }

    static Border Bubble(UIElement child) => new()
    {
        Background = B("messageBrush"), CornerRadius = new CornerRadius(14), Padding = new Thickness(14, 9, 14, 9), HorizontalAlignment = HorizontalAlignment.Right, Child = child,
    };

    /// <summary>A long message shows its start first.</summary>
    Button ShowMore(FrameworkElement body, string key)
    {
        Button button = null!;
        void Apply()
        {
            var full = open.GetValueOrDefault(key);
            body.MaxHeight = full ? double.PositiveInfinity : 96;
            body.ClipToBounds = !full;
            ((TextBlock)button.Content).Text = full ? "Show less" : "Show more";
            AutomationProperties.SetName(button, full ? "Show less" : "Show more");
        }
        button = Word("Show more", () =>
        {
            open[key] = !open.GetValueOrDefault(key);
            Opened();
            Apply();
        });
        button.HorizontalAlignment = HorizontalAlignment.Left;
        button.Margin = new Thickness(-8, 4, 0, -4);
        Apply();
        return button;
    }

    /// <summary>What a scheduled task, another thread or Reframe put into the thread: a bubble folded to its title, with who sent
    /// it under it.</summary>
    FrameworkElement Injected(StackPanel column, UserMessageItem user, InjectedMessage message)
    {
        const string TaskPrefix = "Scheduled task: ", JobPrefix = "Scheduled job: ", From = "Message from ";
        var (head, by) = message.Title.StartsWith(TaskPrefix, StringComparison.Ordinal) ? (message.Title[TaskPrefix.Length..], "Sent by scheduled task")
            : message.Title.StartsWith(JobPrefix, StringComparison.Ordinal) ? (message.Title[JobPrefix.Length..], "Sent by a scheduled job")
            : message.Title == "Scheduled job" ? (message.Title, "Sent by a scheduled job")
            : message.Title.StartsWith(From, StringComparison.Ordinal) ? (message.Title, "Sent by " + message.Title[From.Length..])
            : (message.Title, "");
        column.Children.Add(Bubble(Fold("injected:" + user.Key, head, () => new Border { Margin = new Thickness(0, 4, 0, 2), Child = Markdown(message.Body) })));
        if (by.Length > 0)
        {
            var sender = Text(by);
            sender.HorizontalAlignment = HorizontalAlignment.Right;
            sender.Margin = new Thickness(0, 4, 4, 0);
            column.Children.Add(sender);
        }
        column.Children.Add(Actions(column, user.Timestamp, user.Uuid, () => message.Body, true));
        return column;
    }

    // ---------- the steps ----------

    RowList.Row StepRow(ChatItem item, bool going) => item switch
    {
        ToolGroupItem group => new(group.Key, CallsLook(group), () => new GroupView(this, group), view => ((GroupView)view).Show(group)),
        ToolCallItem call => CallRow(call),
        ThinkingItem thought => new("thinks:" + item.Key, (thought.Text, going), () => Thought(thought, going), view => ShowThought((FoldRow)view, thought, going)),
        AssistantTextItem { Error: not null } error => ErrorRow(error),
        AssistantTextItem prose => ProseRow(prose),
        CompactionItem => new(item.Key, null, () => IconLine("\uE895", "Context automatically compacted")),
        UserMessageItem user when ClientCommand.Parse(user.Text) is { } printed => new(item.Key, printed.Text, () => Fold("printed:" + item.Key, Start(printed.Text), () => Framed(Long(printed.Text, MostInput)), "\uE756")),
        UserMessageItem user when InjectedMessage.Parse(user.Text) is { } notice => new(item.Key, notice.Title, () => Line("↩ " + notice.Title)),
        UserMessageItem user => new(item.Key, user.Text, () => Ask(user)),
        SystemNoticeItem notice => new(item.Key, notice.Text, () => Note(notice.Text)),
        _ => new(item.Key, null, () => new Border()),
    };

    static object CallsLook(ToolGroupItem group)
    {
        var hash = new HashCode();
        foreach (var call in group.Calls) hash.Add(CallLook(call));
        return hash.ToHashCode();
    }

    static (string, string, string?, bool, int) CallLook(ToolCallItem call) => (call.Id, call.Input, call.Result, call.IsError, call.Children.Count == 0 ? 0 : call.Revision);

    /// <summary>The first words of a text, on one line.</summary>
    static string Start(string text)
    {
        var line = string.Join(' ', text[..Math.Min(text.Length, 400)].Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries)).Replace("**", "").Replace("`", "");
        return line.Length > 100 ? line[..99] + "…" : line;
    }

    FoldRow Thought(ThinkingItem thought, bool going)
    {
        var row = new FoldRow(this, "think:" + thought.Key, () => null, "\uEA80");
        ShowThought(row, thought, going);
        return row;
    }

    void ShowThought(FoldRow row, ThinkingItem thought, bool going)
    {
        row.Body = () => new Border { Margin = new Thickness(24, 0, 0, 6), Child = Markdown(thought.Text, "mutedBrush") };
        row.Label((going ? "Thinking · " : "Thought · ") + Start(thought.Text));
        // Its end changes only its word: what you read in it stays.
        if (row.IsOpen && !Equals(row.Tag, thought.Text)) row.Draw();
        row.Tag = thought.Text;
    }

    RowList.Row ErrorRow(AssistantTextItem item, string where = "") => new(where + "error:" + item.Key, item.Text, () =>
    {
        var error = ChatError.From(item.Error!, item.Text);
        var row = new FoldRow(this, where + "error:" + item.Key, () => Framed(Long(error.Raw, MostInput)), "\uE783", B("dangerBrush"));
        row.Label(error.Title, Start(error.Message));
        return row;
    });

    static TextBlock Line(string text)
    {
        var line = Text(text, wrap: true);
        line.Margin = new Thickness(0, 6, 60, 6);
        return line;
    }

    static DockPanel IconLine(string glyph, string text)
    {
        var icon = Glyph(glyph);
        icon.Width = 24;
        return new DockPanel { Margin = new Thickness(0, 5, 0, 5), Children = { icon, Text(text) } };
    }

    /// <summary>Consecutive calls. One is shown by itself; more are folded under what they were, and only that line changes when one
    /// is added or ends.</summary>
    sealed class GroupView : StackPanel
    {
        readonly ChatView chat;
        readonly FoldRow head;
        readonly StackPanel inner = new();
        readonly RowList list;
        ToolGroupItem group;

        public GroupView(ChatView chat, ToolGroupItem group)
        {
            (this.chat, this.group) = (chat, group);
            head = new FoldRow(chat, group.Key, () => null, KindOf(group.Calls[0].Name).Glyph);
            head.Toggled += () => Show(this.group);
            list = new RowList(inner);
            Children.Add(head);
            Children.Add(inner);
            Show(group);
        }

        public void Show(ToolGroupItem now)
        {
            var many = now.Calls.Count > 1;
            // The one that stood alone was open or in use: the group it becomes is open too.
            if (many && inner.Children.Count == 1 && head.Visibility != Visibility.Visible && inner.Children[0] is FoldRow alone && (alone.IsOpen || InHand(inner)))
                chat.open.TryAdd(now.Key, true);
            group = now;
            head.Visibility = many ? Visibility.Visible : Visibility.Collapsed;
            inner.Margin = new Thickness(many ? 24 : 0, 0, 0, 0);
            if (many)
            {
                var failed = now.Calls.Count(c => c.IsError);
                head.Label(now.Label + (now.Calls.Any(c => c.IsPending) ? "  …" : "") + (failed > 0 ? $"  ·  ✕ {failed} failed" : ""));
                head.Draw();
            }
            list.Show(!many || head.IsOpen ? [.. now.Calls.Select(c => chat.CallRow(c))] : []);
        }
    }

    static (string Glyph, Brush Tint) KindOf(string name) => name switch
    {
        "Bash" => ("\uE756", CommandTint),
        "Edit" or "MultiEdit" or "NotebookEdit" => ("\uE70F", EditTint),
        "Write" => ("\uE74E", EditTint),
        "Read" => ("\uE8A5", ReadTint),
        "Grep" or "Glob" or "WebSearch" or "WebFetch" => ("\uE721", ReadTint),
        "Task" or "Agent" => ("\uE77B", AgentTint),
        _ => ("\uE713", CommandTint),
    };

    static string Verb(ToolCallItem call) => (call.Name switch
    {
        "Bash" => call.IsPending ? "Running" : "Ran",
        "Edit" or "MultiEdit" or "NotebookEdit" => call.IsPending ? "Editing" : "Edited",
        "Write" => call.IsPending ? "Writing" : "Wrote",
        "Read" => call.IsPending ? "Reading" : "Read",
        "Grep" or "Glob" => call.IsPending ? "Searching" : "Searched",
        "Task" or "Agent" => "Agent:",
        _ => call.Name,
    } + " " + call.Summary).TrimEnd();

    RowList.Row CallRow(ToolCallItem call, string where = "")
    {
        void Show(FoldRow row)
        {
            row.Body = () => CallBody(call);
            var code = call.ExitCode is { } exit ? $", exit code {exit}" : "";
            row.Label(Verb(call) + (call.IsPending ? "  …" : ""), call.IsError ? $"✕ failed{code}" + (call.ErrorLine.Length > 0 ? ": " + Start(call.ErrorLine) : "") : null);
        }
        return new(where + "call:" + call.Key, CallLook(call), () =>
        {
            var (glyph, tint) = KindOf(call.Name);
            var row = new FoldRow(this, where + "call:" + call.Key, () => CallBody(call), glyph, tint);
            Show(row);
            return row;
        }, view =>
        {
            Show((FoldRow)view);
            if (((FoldRow)view).IsOpen) ((FoldRow)view).Draw();
        });
    }

    FrameworkElement CallBody(ToolCallItem call)
    {
        var inner = new StackPanel { Margin = new Thickness(24, 2, 0, 6) };
        FrameworkElement Input() => Framed(Long(call.Input, MostInput, "textBrush"));
        if (call.Diff.Count > 0)
        {
            inner.Children.Add(DiffCard(call));
            // The lines are the readable part of it: what else was asked for (every place, or one) is in the input.
            inner.Children.Add(Fold("input:" + call.Key, "The whole input", Input));
        }
        else if (call.Input.Length > 0) inner.Children.Add(Input());
        if (call.Diff.Count == 0 || call.Result is { Length: > 0 }) inner.Children.Add(Framed(Long(call.Result ?? "(no result yet)", MostInput, call.IsError ? "textBrush" : "mutedBrush"), "terminalBrush"));
        if (call.Children.Count > 0)
        {
            inner.Children.Add(Note(call.Children.Count == 1 ? "1 step of the subagent" : $"{call.Children.Count} steps of the subagent"));
            foreach (var child in call.Children.Take(60)) inner.Children.Add(StepRow(child, false).Make());
            if (call.Children.Count > 60) inner.Children.Add(Note($"{call.Children.Count - 60} more are not shown."));
        }
        return inner;
    }

    /// <summary>An edit's lines, the file's name above: removed ones start with "-", added ones with "+".</summary>
    FrameworkElement DiffCard(ToolCallItem call)
    {
        const int Most = 300;
        var name = Text(call.Summary);
        name.Margin = new Thickness(0, 0, 0, 4);
        name.ToolTip = call.Target;
        var lines = new StackPanel { Children = { name } };
        void Add(IEnumerable<string> some)
        {
            foreach (var line in some)
                lines.Children.Add(new TextBlock
                {
                    Text = line, FontFamily = Mono, FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap,
                    Background = line[0] == '-' ? RemovedLine : AddedLine, Padding = new Thickness(6, 0, 6, 0),
                });
        }
        Add(call.Diff.Take(Most));
        if (call.Diff.Count > Most)
        {
            Button more = null!;
            more = Word($"Show {call.Diff.Count - Most:N0} more lines", () =>
            {
                Opened();
                lines.Children.Remove(more);
                Add(call.Diff.Skip(Most));
            });
            more.HorizontalAlignment = HorizontalAlignment.Left;
            lines.Children.Add(more);
        }
        return Framed(lines);
    }

    /// <summary>"Edited 3 files" and the files, with the lines the turn's edits asked to add and remove.</summary>
    FrameworkElement FilesCard(List<string> files, string key, Dictionary<string, (int Added, int Removed)> counts)
    {
        var total = Counts(counts.Values.Sum(c => c.Added), counts.Values.Sum(c => c.Removed));
        DockPanel.SetDock(total, Dock.Right);
        var title = Text(files.Count == 1 ? "Edited 1 file" : $"Edited {files.Count} files", "textBrush", "Text13");
        title.FontWeight = FontWeights.SemiBold;
        var card = new StackPanel { Children = { new DockPanel { Margin = new Thickness(0, 0, 0, 4), Children = { total, title } } } };
        foreach (var file in files.Take(3)) card.Children.Add(FileLine(file, counts[file]));
        if (files.Count > 3)
            card.Children.Add(Fold(key, files.Count == 4 ? "1 more file" : $"{files.Count - 3} more files", () =>
            {
                var more = new StackPanel();
                foreach (var file in files.Skip(3)) more.Children.Add(FileLine(file, counts[file]));
                return more;
            }));
        return new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(10),
            Padding = new Thickness(12, 8, 12, 8), Margin = new Thickness(0, 4, 0, 8), Child = card,
        };
    }

    FrameworkElement FileLine(string file, (int Added, int Removed) count)
    {
        var numbers = Counts(count.Added, count.Removed);
        DockPanel.SetDock(numbers, Dock.Right);
        var where = FileOf(file);
        var words = Text(where.Kind == PathKind.Local ? LocalFile.Relative(where.Path, thread.Folder()) : file);
        FrameworkElement name = words;
        if (where.Kind == PathKind.Local)
        {
            var link = Bare(words, "Open " + words.Text, () => _ = OpenAsync(where.Path, false), where.Path);
            link.ContextMenu = FileMenu(where);
            link.HorizontalAlignment = HorizontalAlignment.Left;
            name = link;
        }
        return new DockPanel { Margin = new Thickness(0, 3, 0, 3), Children = { numbers, name } };
    }

    /// <summary>"+12 -3"; nothing when both are zero.</summary>
    static TextBlock Counts(int added, int removed)
    {
        var block = Text("");
        block.Margin = new Thickness(10, 0, 0, 0);
        if (added > 0) block.Inlines.Add(new Run("+" + added) { Foreground = AddedText });
        if (added > 0 && removed > 0) block.Inlines.Add(new Run(" "));
        if (removed > 0) block.Inlines.Add(new Run("-" + removed) { Foreground = RemovedText });
        return block;
    }
}
