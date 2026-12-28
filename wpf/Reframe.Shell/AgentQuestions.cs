// Native modeless presentation of OpenClaude AskUserQuestionTool (Twigpine/openclaude @ 2fb88b8).
using System.Globalization;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;

namespace Reframe.Shell;

static class AgentQuestions
{
    internal static Window Create(Window owner, string thread, JsonObject view, Action<JsonObject?> complete)
    {
        var controller = new Controller(owner, thread, view, complete);
        return controller.Window;
    }

    sealed class Controller
    {
        readonly JsonArray questions;
        readonly bool planning;
        readonly string provider;
        readonly bool isHtmlFormat;
        readonly string planPath;
        readonly string planText;
        readonly string reason;
        readonly bool hasReviewTab;
        readonly List<QuestionPage> pages = [];
        readonly List<Button> navChips = [];
        readonly Action<JsonObject?> finish;

        readonly StackPanel navBar = new() { Orientation = Orientation.Horizontal };
        readonly ContentControl pageHost = new();
        readonly Border editorOverlay = new() { Visibility = Visibility.Collapsed, Padding = new Thickness(16) };
        readonly TextBox editorBox = AgentInterviewCommon.ExactSourceBox("", "InlineEditorBox", "Expanded text editor", readOnly: false);
        readonly TextBlock editorTitle = AgentInterviewCommon.Text("", bold: true);
        Action<string>? editorApply;
        UIElement? editorReturnFocus;

        readonly Button backBtn;
        readonly Button nextBtn;
        readonly Button skipBtn;
        readonly Button submitBtn;
        bool highlightCode;
        int currentIndex;

        public Window Window { get; }

        public Controller(Window owner, string thread, JsonObject view, Action<JsonObject?> complete)
        {
            questions = view["questions"] as JsonArray ?? [];
            planning = (bool?)view["planning"] == true;
            provider = (string?)view["provider"] ?? "claude";
            isHtmlFormat = string.Equals((string?)view["format"], "html", StringComparison.OrdinalIgnoreCase);
            planPath = (string?)view["path"] ?? "session://plan.md";
            planText = (string?)view["plan"] ?? "";
            highlightCode = (bool?)view["highlight"] ?? true;
            reason = (string?)view["reason"] ?? "Only you can answer. A response never grants tool permission.";

            Window = AgentInterviewCommon.CreateWindow(owner, $"Questions — {thread}", 780, 660, 480, 380, "AgentQuestionsWindow");
            finish = AgentInterviewCommon.AttachCompletion(Window, complete);

            for (var i = 0; i < questions.Count; i++)
            {
                if (questions[i] is JsonObject q)
                    pages.Add(new QuestionPage(this, i, q));
            }
            hasReviewTab = !(pages.Count == 1 && pages[0].IsSingleSelectChoice);

            backBtn = AgentInterviewCommon.LiteralButton("← Back", "QuestionsBack", "Previous question");
            nextBtn = AgentInterviewCommon.LiteralButton("Next →", "QuestionsNext", "Next question");
            skipBtn = AgentInterviewCommon.LiteralButton("Skip", "QuestionsSkip", "Skip current question");
            submitBtn = AgentInterviewCommon.LiteralButton(hasReviewTab ? "Submit answers" : "Send answer", "QuestionsSubmit", hasReviewTab ? "Submit answers" : "Send answer");

            BuildLayout();
            WireKeyboard();
            NavigateTo(0);
        }

        void BuildLayout()
        {
            var rootGrid = new Grid();
            var dock = new DockPanel { Margin = new Thickness(16) };

            var header = BuildHeader();
            DockPanel.SetDock(header, Dock.Top);
            dock.Children.Add(header);

            var footer = BuildFooter();
            DockPanel.SetDock(footer, Dock.Bottom);
            dock.Children.Add(footer);

            dock.Children.Add(pageHost);
            rootGrid.Children.Add(dock);
            rootGrid.Children.Add(BuildEditorOverlay());
            Window.Content = rootGrid;
        }

        UIElement BuildHeader()
        {
            var stack = new StackPanel { Margin = new Thickness(0, 0, 0, 10) };
            var reasonBlock = AgentInterviewCommon.Text(reason, muted: true);
            AutomationProperties.SetAutomationId(reasonBlock, "QuestionsReason");
            stack.Children.Add(reasonBlock);

            if (planning && !string.IsNullOrEmpty(planText))
                stack.Children.Add(BuildPlanDraftExpander());

            var navScroll = new ScrollViewer
            {
                Content = navBar,
                HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
                VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
                Margin = new Thickness(0, 8, 0, 0),
            };
            for (var i = 0; i < pages.Count; i++)
            {
                var idx = i;
                var chip = AgentInterviewCommon.LiteralButton($"{i + 1}. {pages[i].Header}", $"QuestionTab_{i}", $"Question {i + 1}: {pages[i].Header}");
                chip.Padding = new Thickness(8, 4, 8, 4);
                chip.Margin = new Thickness(0, 0, 6, 0);
                chip.Click += (_, _) => NavigateTo(idx);
                navChips.Add(chip);
                navBar.Children.Add(chip);
            }
            if (hasReviewTab)
            {
                var reviewChip = AgentInterviewCommon.LiteralButton("Review", "QuestionTab_Review", "Review your answers");
                reviewChip.Padding = new Thickness(8, 4, 8, 4);
                reviewChip.Click += (_, _) => NavigateTo(pages.Count);
                navChips.Add(reviewChip);
                navBar.Children.Add(reviewChip);
            }
            stack.Children.Add(navScroll);
            return stack;
        }

        UIElement BuildPlanDraftExpander()
        {
            var panel = new StackPanel { Margin = new Thickness(0, 6, 0, 0) };
            var toggle = AgentInterviewCommon.LiteralButton($"Planning: {planPath} (Show draft)", "TogglePlanDraft", "Show current plan draft");
            toggle.Padding = new Thickness(8, 3, 8, 3);
            toggle.HorizontalAlignment = HorizontalAlignment.Left;

            var draftBox = new Border
            {
                Visibility = Visibility.Collapsed,
                BorderThickness = new Thickness(1),
                BorderBrush = SystemColors.ActiveBorderBrush,
                Margin = new Thickness(0, 4, 0, 0),
                MaxHeight = 200,
                Child = AgentInterviewCommon.InertPreview(planText, highlightCode, isHtmlFormat: false, showSource: false, "PlanDraftPreview"),
            };
            toggle.Click += (_, _) =>
            {
                var show = draftBox.Visibility != Visibility.Visible;
                draftBox.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
                toggle.Content = new TextBlock { Text = show ? $"Planning: {planPath} (Hide draft)" : $"Planning: {planPath} (Show draft)" };
            };
            panel.Children.Add(toggle);
            panel.Children.Add(draftBox);
            return panel;
        }

        UIElement BuildFooter()
        {
            var outer = new WrapPanel
            {
                Orientation = Orientation.Horizontal,
                HorizontalAlignment = HorizontalAlignment.Right,
                Margin = new Thickness(0, 12, 0, 0),
            };
            var cancelBtn = AgentInterviewCommon.LiteralButton("Cancel", "QuestionsCancel", "Cancel and decline");
            cancelBtn.Margin = new Thickness(0, 4, 8, 0);
            cancelBtn.Click += (_, _) => finish(null);

            var chatBtn = AgentInterviewCommon.LiteralButton("Chat about this", "QuestionsChat", "Chat about these questions");
            chatBtn.Margin = new Thickness(0, 4, 8, 0);
            chatBtn.Click += (_, _) => SubmitOutcome("chat");

            var moreBtn = AgentInterviewCommon.LiteralButton("Ask more", "QuestionsMore", "Request more questions");
            moreBtn.Margin = new Thickness(0, 4, 8, 0);
            moreBtn.Click += (_, _) => SubmitOutcome("more");

            outer.Children.Add(cancelBtn);
            outer.Children.Add(chatBtn);
            outer.Children.Add(moreBtn);

            if (planning)
            {
                var finishBtn = AgentInterviewCommon.LiteralButton("Skip interview & plan", "QuestionsFinish", "Skip interview and plan immediately");
                finishBtn.Margin = new Thickness(0, 4, 8, 0);
                finishBtn.Click += (_, _) => SubmitOutcome("finish");
                outer.Children.Add(finishBtn);
            }

            skipBtn.Margin = new Thickness(0, 4, 8, 0);
            skipBtn.Click += (_, _) => SkipCurrent();
            outer.Children.Add(skipBtn);

            if (navChips.Count > 1)
            {
                backBtn.Margin = new Thickness(0, 4, 8, 0);
                backBtn.Click += (_, _) => NavigateTo(Math.Max(0, currentIndex - 1));
                nextBtn.Margin = new Thickness(0, 4, 8, 0);
                nextBtn.Click += (_, _) => NavigateTo(Math.Min(navChips.Count - 1, currentIndex + 1));
                outer.Children.Add(backBtn);
                outer.Children.Add(nextBtn);
            }

            submitBtn.Margin = new Thickness(0, 4, 0, 0);
            submitBtn.Click += (_, _) => SubmitOutcome("submit");
            outer.Children.Add(submitBtn);
            return outer;
        }

        UIElement BuildEditorOverlay()
        {
            editorOverlay.Background = SystemColors.WindowBrush;
            var dock = new DockPanel();
            DockPanel.SetDock(editorTitle, Dock.Top);
            editorTitle.Margin = new Thickness(0, 0, 0, 8);
            dock.Children.Add(editorTitle);

            var bar = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 10, 0, 0) };
            var cancelEdit = AgentInterviewCommon.LiteralButton("Cancel", "InlineEditorCancel", "Cancel expanded edit");
            cancelEdit.Click += (_, _) => CloseInlineEditor(save: false);
            var saveEdit = AgentInterviewCommon.LiteralButton("Apply", "InlineEditorApply", "Apply expanded edit");
            saveEdit.Margin = new Thickness(8, 0, 0, 0);
            saveEdit.Click += (_, _) => CloseInlineEditor(save: true);
            bar.Children.Add(cancelEdit);
            bar.Children.Add(saveEdit);
            DockPanel.SetDock(bar, Dock.Bottom);
            dock.Children.Add(bar);

            editorBox.TextWrapping = TextWrapping.Wrap;
            dock.Children.Add(editorBox);
            editorOverlay.Child = dock;
            return editorOverlay;
        }

        internal void OpenInlineEditor(string title, string initialText, Action<string> apply, UIElement returnFocus)
        {
            editorTitle.Text = title;
            editorBox.Text = initialText;
            editorApply = apply;
            editorReturnFocus = returnFocus;
            editorOverlay.Visibility = Visibility.Visible;
            editorBox.Focus();
            editorBox.CaretIndex = editorBox.Text.Length;
        }

        void CloseInlineEditor(bool save)
        {
            if (save && editorApply is not null) editorApply(editorBox.Text);
            editorOverlay.Visibility = Visibility.Collapsed;
            editorApply = null;
            editorReturnFocus?.Focus();
            editorReturnFocus = null;
            RefreshState();
        }

        void WireKeyboard()
        {
            Window.PreviewKeyDown += (_, e) =>
            {
                if (editorOverlay.Visibility == Visibility.Visible)
                {
                    if (e.Key == Key.Escape) { e.Handled = true; CloseInlineEditor(save: false); }
                    return;
                }
                if (e.Key == Key.Enter && Keyboard.Modifiers == ModifierKeys.Control)
                {
                    if (submitBtn.IsEnabled) { e.Handled = true; SubmitOutcome("submit"); }
                    return;
                }
                if (e.Key == Key.Escape)
                {
                    if (AgentInterviewCommon.IsTextInputFocused() && currentIndex < pages.Count)
                    {
                        e.Handled = true;
                        pages[currentIndex].FocusPrimaryChoice();
                    }
                    else
                    {
                        e.Handled = true;
                        finish(null);
                    }
                    return;
                }
                if (AgentInterviewCommon.IsTextInputFocused()) return;

                if (e.Key == Key.PageUp && currentIndex > 0) { e.Handled = true; NavigateTo(currentIndex - 1); }
                else if (e.Key == Key.PageDown && currentIndex < navChips.Count - 1) { e.Handled = true; NavigateTo(currentIndex + 1); }
                else if (currentIndex < pages.Count) pages[currentIndex].HandleKeyDown(e);
            };
            Window.PreviewTextInput += (_, e) =>
            {
                if (editorOverlay.Visibility == Visibility.Visible || AgentInterviewCommon.IsTextInputFocused()) return;
                if (currentIndex < pages.Count) pages[currentIndex].HandleTextInput(e);
            };
        }

        void NavigateTo(int index)
        {
            currentIndex = Math.Clamp(index, 0, Math.Max(0, navChips.Count - 1));
            if (currentIndex < pages.Count)
                pageHost.Content = pages[currentIndex].Root;
            else
                pageHost.Content = BuildReviewPage();
            RefreshState();
        }

        void SkipCurrent()
        {
            if (currentIndex < pages.Count)
            {
                pages[currentIndex].ClearAnswer();
                if (currentIndex < navChips.Count - 1) NavigateTo(currentIndex + 1);
                else RefreshState();
            }
        }

        UIElement BuildReviewPage()
        {
            var stack = new StackPanel();
            stack.Children.Add(AgentInterviewCommon.Text("Review your answers", bold: true, fontSize: 15));
            var unansweredCount = pages.Count(p => p.BuildRow() is null);
            if (unansweredCount > 0)
            {
                var warn = AgentInterviewCommon.Text(
                    $"{unansweredCount} of {pages.Count} question(s) unanswered. You can still submit partial answers or click a question to edit.",
                    bold: true);
                warn.Margin = new Thickness(0, 6, 0, 8);
                AutomationProperties.SetAutomationId(warn, "ReviewIncompleteWarning");
                stack.Children.Add(warn);
            }
            for (var i = 0; i < pages.Count; i++)
            {
                var idx = i;
                var page = pages[i];
                var card = new Border
                {
                    BorderThickness = new Thickness(1),
                    BorderBrush = SystemColors.ActiveBorderBrush,
                    Padding = new Thickness(10),
                    Margin = new Thickness(0, 4, 0, 4),
                };
                var inner = new StackPanel();
                var titleRow = new DockPanel();
                var editBtn = AgentInterviewCommon.LiteralButton("Edit", $"ReviewEdit_{i}", $"Edit question {i + 1}");
                editBtn.Padding = new Thickness(8, 2, 8, 2);
                editBtn.Click += (_, _) => NavigateTo(idx);
                DockPanel.SetDock(editBtn, Dock.Right);
                titleRow.Children.Add(editBtn);
                titleRow.Children.Add(AgentInterviewCommon.Text($"{i + 1}. {page.Header} — {page.QuestionText}", bold: true));
                inner.Children.Add(titleRow);

                var summary = AgentInterviewCommon.Text(page.SummaryText());
                summary.Margin = new Thickness(0, 4, 0, 0);
                AutomationProperties.SetAutomationId(summary, $"ReviewAnswer_{i}");
                inner.Children.Add(summary);
                card.Child = inner;
                stack.Children.Add(card);
            }
            return new ScrollViewer { Content = stack, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        }

        internal void RefreshState()
        {
            for (var i = 0; i < pages.Count; i++)
            {
                var answered = pages[i].BuildRow() is not null;
                var mark = answered ? "✓ " : "";
                var prefix = i == currentIndex ? "▸ " : "";
                navChips[i].Content = new TextBlock { Text = $"{prefix}{mark}{i + 1}. {pages[i].Header}", FontWeight = i == currentIndex ? FontWeights.Bold : FontWeights.Normal };
            }
            if (hasReviewTab)
            {
                var reviewIdx = pages.Count;
                var prefix = currentIndex == reviewIdx ? "▸ " : "";
                navChips[reviewIdx].Content = new TextBlock { Text = $"{prefix}Review", FontWeight = currentIndex == reviewIdx ? FontWeights.Bold : FontWeights.Normal };
            }
            backBtn.IsEnabled = currentIndex > 0;
            nextBtn.IsEnabled = currentIndex < navChips.Count - 1;
            skipBtn.Visibility = currentIndex < pages.Count ? Visibility.Visible : Visibility.Collapsed;
            submitBtn.IsEnabled = hasReviewTab
                ? currentIndex == pages.Count
                : pages.Count == 1 && pages[0].BuildRow() is not null;
        }

        void SubmitOutcome(string outcome)
        {
            var rows = new JsonArray();
            foreach (var page in pages) rows.Add(page.BuildRow());
            finish(new JsonObject { ["outcome"] = outcome, ["rows"] = rows });
        }

        internal bool HighlightCode { get => highlightCode; set { highlightCode = value; foreach (var p in pages) p.RefreshPreview(); } }
        internal bool IsHtmlFormat => isHtmlFormat;
        internal string Provider => provider;
    }

    sealed class QuestionPage
    {
        readonly Controller owner;
        readonly int index;
        readonly string kind;
        readonly bool multiSelect;
        readonly bool hasPreview;
        readonly List<JsonObject> options = [];
        readonly List<ToggleButton> choiceButtons = [];
        readonly ToggleButton? otherToggle;
        readonly TextBox? otherBox;
        readonly TextBox? notesBox;
        readonly TextBox? textBox;
        readonly TextBox? numberBox;
        readonly TextBlock? numberError;
        readonly double numMin, numMax;
        readonly double? numStep;
        readonly string? numUnit;
        readonly InterviewImageBar imageBar;
        readonly ContentControl? previewHost;
        readonly TextBlock? previewMeta;
        readonly CheckBox? highlightToggle;
        readonly CheckBox? sourceToggle;
        int focusedOption;

        public string Header { get; }
        public string QuestionText { get; }
        public bool IsSingleSelectChoice => kind == "choice" && !multiSelect;
        public FrameworkElement Root { get; }

        public QuestionPage(Controller owner, int index, JsonObject q)
        {
            this.owner = owner;
            this.index = index;
            Header = (string?)q["header"] ?? $"Q{index + 1}";
            QuestionText = (string?)q["question"] ?? "";
            kind = (string?)q["kind"] ?? "choice";
            multiSelect = (bool?)q["multiSelect"] == true;
            imageBar = new InterviewImageBar(owner.Provider, $"Q{index}", owner.RefreshState);

            if (kind == "choice" && q["options"] is JsonArray opts)
            {
                foreach (var o in opts.OfType<JsonObject>()) options.Add(o);
                hasPreview = !multiSelect && options.Any(o => !string.IsNullOrEmpty((string?)o["preview"]));
            }
            if (kind == "number")
            {
                numMin = (double?)q["min"] ?? 0;
                numMax = (double?)q["max"] ?? 0;
                numStep = (double?)q["step"];
                numUnit = (string?)q["unit"];
            }

            if (kind == "text")
            {
                textBox = BuildTextQuestion(out var root);
                Root = root;
            }
            else if (kind == "number")
            {
                numberBox = BuildNumberQuestion(q, out numberError, out var root);
                Root = root;
            }
            else if (hasPreview)
            {
                Root = BuildPreviewChoiceQuestion(out notesBox, out previewHost, out previewMeta, out highlightToggle, out sourceToggle);
                RefreshPreview();
            }
            else
            {
                Root = BuildStandardChoiceQuestion(out otherToggle, out otherBox, out notesBox);
            }
        }

        TextBox BuildTextQuestion(out FrameworkElement root)
        {
            var stack = new StackPanel();
            stack.Children.Add(AgentInterviewCommon.Text(QuestionText, bold: true, fontSize: 14));
            var box = new TextBox
            {
                AcceptsReturn = true,
                TextWrapping = TextWrapping.Wrap,
                MinHeight = 100,
                MaxLength = 8192,
                Margin = new Thickness(0, 8, 0, 4),
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            };
            AutomationProperties.SetAutomationId(box, $"Q{index}_TextInput");
            AutomationProperties.SetName(box, $"Answer for {Header}");
            box.TextChanged += (_, _) => owner.RefreshState();
            WireCtrlG(box, $"Edit answer — {Header}");
            imageBar.AttachPasteHandler(box);
            stack.Children.Add(box);
            stack.Children.Add(imageBar.Root);
            root = new ScrollViewer { Content = stack, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
            return box;
        }

        TextBox BuildNumberQuestion(JsonObject q, out TextBlock errorBlock, out FrameworkElement root)
        {
            var stack = new StackPanel();
            stack.Children.Add(AgentInterviewCommon.Text(QuestionText, bold: true, fontSize: 14));
            var hints = new List<string> { $"Range: {numMin.ToString(CultureInfo.InvariantCulture)} to {numMax.ToString(CultureInfo.InvariantCulture)}" };
            if (numStep is { } s) hints.Add($"step: {s.ToString(CultureInfo.InvariantCulture)}");
            if (!string.IsNullOrWhiteSpace(numUnit)) hints.Add($"unit: {numUnit}");
            if ((double?)q["defaultValue"] is { } dv) hints.Add($"suggested: {dv.ToString(CultureInfo.InvariantCulture)}");
            stack.Children.Add(AgentInterviewCommon.Text(string.Join("  ·  ", hints), muted: true));

            var box = new TextBox { MaxLength = 64, Margin = new Thickness(0, 8, 0, 4) };
            AutomationProperties.SetAutomationId(box, $"Q{index}_NumberInput");
            AutomationProperties.SetName(box, $"Numeric answer for {Header}");
            errorBlock = AgentInterviewCommon.Text("", muted: true);
            AutomationProperties.SetAutomationId(errorBlock, $"Q{index}_NumberError");
            var err = errorBlock;
            box.TextChanged += (_, _) =>
            {
                err.Text = ValidateNumber(box.Text, out _) ?? "";
                owner.RefreshState();
            };
            imageBar.AttachPasteHandler(box);
            stack.Children.Add(box);
            stack.Children.Add(errorBlock);
            stack.Children.Add(imageBar.Root);
            root = new ScrollViewer { Content = stack, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
            return box;
        }

        FrameworkElement BuildStandardChoiceQuestion(out ToggleButton otherBtn, out TextBox otherInput, out TextBox notesInput)
        {
            var stack = new StackPanel();
            stack.Children.Add(AgentInterviewCommon.Text(QuestionText, bold: true, fontSize: 14));
            var groupName = $"Q{index}_Group_{Guid.NewGuid():N}";
            for (var i = 0; i < options.Count; i++)
            {
                var opt = options[i];
                var btn = CreateChoiceButton(i, opt, groupName);
                choiceButtons.Add(btn);
                stack.Children.Add(btn);
            }

            otherBtn = multiSelect ? new CheckBox() : new RadioButton { GroupName = groupName };
            otherBtn.Content = AgentInterviewCommon.Text($"{options.Count + 1}. Other");
            otherBtn.Margin = new Thickness(0, 6, 0, 2);
            AutomationProperties.SetAutomationId(otherBtn, $"Q{index}_OtherToggle");
            AutomationProperties.SetName(otherBtn, "Other");

            otherInput = new TextBox { MaxLength = 1000, IsEnabled = false, Margin = new Thickness(22, 2, 0, 6) };
            AutomationProperties.SetAutomationId(otherInput, $"Q{index}_OtherInput");
            AutomationProperties.SetName(otherInput, "Other custom answer");
            var localOther = otherInput;
            otherBtn.Checked += (_, _) => { localOther.IsEnabled = true; owner.RefreshState(); };
            otherBtn.Unchecked += (_, _) => { localOther.IsEnabled = false; owner.RefreshState(); };
            otherInput.TextChanged += (_, _) => owner.RefreshState();
            WireCtrlG(otherInput, $"Edit Other — {Header}");
            imageBar.AttachPasteHandler(otherInput);

            stack.Children.Add(otherBtn);
            stack.Children.Add(otherInput);
            notesInput = BuildNotesBlock(stack);
            stack.Children.Add(imageBar.Root);
            return new ScrollViewer { Content = stack, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        }

        FrameworkElement BuildPreviewChoiceQuestion(out TextBox notesInput, out ContentControl pHost, out TextBlock pMeta, out CheckBox hlToggle, out CheckBox srcToggle)
        {
            var grid = new Grid();
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star), MinWidth = 200 });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(12) });
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1.2, GridUnitType.Star), MinWidth = 240 });

            var left = new StackPanel();
            left.Children.Add(AgentInterviewCommon.Text(QuestionText, bold: true, fontSize: 14));
            var groupName = $"Q{index}_PreviewGroup_{Guid.NewGuid():N}";
            for (var i = 0; i < options.Count; i++)
            {
                var idx = i;
                var btn = CreateChoiceButton(i, options[i], groupName);
                btn.GotFocus += (_, _) => { focusedOption = idx; RefreshPreview(); };
                btn.Checked += (_, _) => { focusedOption = idx; RefreshPreview(); };
                choiceButtons.Add(btn);
                left.Children.Add(btn);
            }
            notesInput = BuildNotesBlock(left);
            left.Children.Add(imageBar.Root);
            var leftScroll = new ScrollViewer { Content = left, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
            Grid.SetColumn(leftScroll, 0);
            grid.Children.Add(leftScroll);

            var right = new DockPanel();
            var bar = new WrapPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 4) };
            pMeta = AgentInterviewCommon.Text("Preview", bold: true);
            pMeta.Margin = new Thickness(0, 0, 10, 0);
            hlToggle = new CheckBox { Content = AgentInterviewCommon.Text("Highlight"), IsChecked = owner.HighlightCode, Margin = new Thickness(0, 0, 10, 0) };
            AutomationProperties.SetAutomationId(hlToggle, $"Q{index}_PreviewHighlight");
            var localHl = hlToggle;
            hlToggle.Click += (_, _) => owner.HighlightCode = localHl.IsChecked == true;
            srcToggle = new CheckBox { Content = AgentInterviewCommon.Text("Source"), IsChecked = owner.IsHtmlFormat };
            AutomationProperties.SetAutomationId(srcToggle, $"Q{index}_PreviewSource");
            srcToggle.Click += (_, _) => RefreshPreview();
            bar.Children.Add(pMeta);
            if (!owner.IsHtmlFormat) bar.Children.Add(hlToggle);
            bar.Children.Add(srcToggle);
            DockPanel.SetDock(bar, Dock.Top);
            right.Children.Add(bar);

            pHost = new ContentControl();
            var previewBorder = new Border
            {
                BorderThickness = new Thickness(1),
                BorderBrush = SystemColors.ActiveBorderBrush,
                Child = pHost,
            };
            right.Children.Add(previewBorder);
            Grid.SetColumn(right, 2);
            grid.Children.Add(right);
            return grid;
        }

        ToggleButton CreateChoiceButton(int i, JsonObject opt, string groupName)
        {
            ToggleButton btn = multiSelect ? new CheckBox() : new RadioButton { GroupName = groupName };
            btn.Content = AgentInterviewCommon.Text($"{i + 1}. {opt["label"]} — {opt["description"]}");
            btn.Margin = new Thickness(0, 5, 0, 2);
            btn.HorizontalContentAlignment = HorizontalAlignment.Stretch;
            AutomationProperties.SetAutomationId(btn, $"Q{index}_Option_{i}");
            AutomationProperties.SetName(btn, $"{i + 1}. {opt["label"]}");
            btn.Checked += (_, _) => owner.RefreshState();
            btn.Unchecked += (_, _) => owner.RefreshState();
            return btn;
        }

        TextBox BuildNotesBlock(Panel parent)
        {
            var row = new DockPanel { Margin = new Thickness(0, 8, 0, 2) };
            var expandBtn = AgentInterviewCommon.LiteralButton("Edit (Ctrl+G)", $"Q{index}_NotesExpand", "Expand notes editor");
            expandBtn.Padding = new Thickness(6, 1, 6, 1);
            DockPanel.SetDock(expandBtn, Dock.Right);
            row.Children.Add(expandBtn);
            row.Children.Add(AgentInterviewCommon.Text("Notes (optional, press n)", muted: true));
            parent.Children.Add(row);

            var box = new TextBox { MaxLength = 1000, TextWrapping = TextWrapping.Wrap, AcceptsReturn = true, MinHeight = 42 };
            AutomationProperties.SetAutomationId(box, $"Q{index}_NotesInput");
            AutomationProperties.SetName(box, $"Notes for {Header}");
            expandBtn.Click += (_, _) => owner.OpenInlineEditor($"Notes — {Header}", box.Text, t => box.Text = t, box);
            WireCtrlG(box, $"Notes — {Header}");
            imageBar.AttachPasteHandler(box);
            parent.Children.Add(box);
            return box;
        }

        void WireCtrlG(TextBox box, string title)
        {
            box.PreviewKeyDown += (_, e) =>
            {
                if (e.Key == Key.G && Keyboard.Modifiers == ModifierKeys.Control)
                {
                    e.Handled = true;
                    owner.OpenInlineEditor(title, box.Text, t => box.Text = t, box);
                }
            };
        }

        public void RefreshPreview()
        {
            if (previewHost is null || previewMeta is null) return;
            if (highlightToggle is not null) highlightToggle.IsChecked = owner.HighlightCode;
            if (focusedOption < 0 || focusedOption >= options.Count) { previewHost.Content = null; return; }
            var preview = (string?)options[focusedOption]["preview"];
            if (string.IsNullOrEmpty(preview))
            {
                previewMeta.Text = $"Preview ({options[focusedOption]["label"]}) — none";
                previewHost.Content = AgentInterviewCommon.Text("No preview for this option.", muted: true);
                return;
            }
            var lines = preview.Split('\n').Length;
            previewMeta.Text = $"Preview: {options[focusedOption]["label"]} ({lines} line{(lines == 1 ? "" : "s")})";
            previewHost.Content = AgentInterviewCommon.InertPreview(
                preview,
                owner.HighlightCode,
                owner.IsHtmlFormat,
                sourceToggle?.IsChecked == true,
                $"Q{index}_PreviewContent");
        }

        public void FocusPrimaryChoice()
        {
            if (choiceButtons.Count > 0) choiceButtons[Math.Clamp(focusedOption, 0, choiceButtons.Count - 1)].Focus();
            else if (textBox is not null) textBox.Focus();
            else if (numberBox is not null) numberBox.Focus();
        }

        public void HandleKeyDown(KeyEventArgs e)
        {
            if (choiceButtons.Count == 0) return;
            var down = e.Key == Key.Down || (e.Key == Key.N && Keyboard.Modifiers == ModifierKeys.Control);
            var up = e.Key == Key.Up || (e.Key == Key.P && Keyboard.Modifiers == ModifierKeys.Control);
            if (down)
            {
                e.Handled = true;
                focusedOption = (focusedOption + 1) % choiceButtons.Count;
                choiceButtons[focusedOption].Focus();
                RefreshPreview();
            }
            else if (up)
            {
                e.Handled = true;
                focusedOption = (focusedOption - 1 + choiceButtons.Count) % choiceButtons.Count;
                choiceButtons[focusedOption].Focus();
                RefreshPreview();
            }
            else if (e.Key == Key.Space && focusedOption >= 0 && focusedOption < choiceButtons.Count)
            {
                e.Handled = true;
                var btn = choiceButtons[focusedOption];
                btn.IsChecked = multiSelect ? btn.IsChecked != true : true;
            }
        }

        public void HandleTextInput(TextCompositionEventArgs e)
        {
            if (e.Text == "j" && choiceButtons.Count > 0)
            {
                e.Handled = true;
                focusedOption = (focusedOption + 1) % choiceButtons.Count;
                choiceButtons[focusedOption].Focus();
                RefreshPreview();
                return;
            }
            if (e.Text == "k" && choiceButtons.Count > 0)
            {
                e.Handled = true;
                focusedOption = (focusedOption - 1 + choiceButtons.Count) % choiceButtons.Count;
                choiceButtons[focusedOption].Focus();
                RefreshPreview();
                return;
            }
            if (e.Text == "n" && notesBox is not null)
            {
                e.Handled = true;
                notesBox.Focus();
                return;
            }
            var digit = AgentInterviewCommon.DigitIndex(e.Text);
            if (digit >= 0 && digit < choiceButtons.Count)
            {
                e.Handled = true;
                focusedOption = digit;
                choiceButtons[digit].Focus();
                choiceButtons[digit].IsChecked = multiSelect ? choiceButtons[digit].IsChecked != true : true;
                RefreshPreview();
            }
            else if (digit == choiceButtons.Count && otherToggle is not null)
            {
                e.Handled = true;
                otherToggle.IsChecked = multiSelect ? otherToggle.IsChecked != true : true;
                if (otherToggle.IsChecked == true) otherBox?.Focus();
            }
        }

        public void ClearAnswer()
        {
            foreach (var btn in choiceButtons) btn.IsChecked = false;
            if (otherToggle is not null) otherToggle.IsChecked = false;
            if (otherBox is not null) otherBox.Text = "";
            if (notesBox is not null) notesBox.Text = "";
            if (textBox is not null) textBox.Text = "";
            if (numberBox is not null) numberBox.Text = "";
            imageBar.Clear();
        }

        public JsonObject? BuildRow()
        {
            var images = imageBar.ToBase64Array();
            if (kind == "text")
            {
                var val = textBox?.Text.Trim() ?? "";
                if (string.IsNullOrEmpty(val)) return null;
                var obj = new JsonObject { ["value"] = val };
                if (images is not null) obj["images"] = images;
                return obj;
            }
            if (kind == "number")
            {
                var raw = numberBox?.Text.Trim() ?? "";
                if (ValidateNumber(raw, out _) is not null) return null;
                var obj = new JsonObject { ["value"] = raw };
                if (images is not null) obj["images"] = images;
                return obj;
            }

            var selected = new JsonArray();
            for (var i = 0; i < choiceButtons.Count; i++)
                if (choiceButtons[i].IsChecked == true) selected.Add(i);

            var other = otherToggle?.IsChecked == true ? otherBox?.Text.Trim() : null;
            if (string.IsNullOrWhiteSpace(other)) other = null;

            if (selected.Count == 0 && other is null && (hasPreview || images is null))
                return null;
            if (!multiSelect && selected.Count + (other is not null ? 1 : 0) > 1)
                return null;

            var row = new JsonObject { ["selected"] = selected };
            if (other is not null) row["other"] = other;
            var notes = notesBox?.Text.Trim();
            if (!string.IsNullOrWhiteSpace(notes)) row["notes"] = notes;
            if (images is not null) row["images"] = images;
            return row;
        }

        public string SummaryText()
        {
            var row = BuildRow();
            if (row is null) return "(unanswered)";
            if (kind == "text") return (string?)row["value"] ?? "(unanswered)";
            if (kind == "number")
            {
                var v = (string?)row["value"] ?? "";
                return string.IsNullOrWhiteSpace(numUnit) ? v : $"{v} {numUnit}";
            }
            var parts = new List<string>();
            if (row["selected"] is JsonArray sel)
            {
                foreach (var idx in sel)
                {
                    if ((int?)idx is { } i && i >= 0 && i < options.Count)
                        parts.Add((string?)options[i]["label"] ?? $"#{i + 1}");
                }
            }
            if ((string?)row["other"] is { Length: > 0 } o) parts.Add($"Other: {o}");
            else if (parts.Count == 0 && imageBar.Count > 0) parts.Add("[Other: attached image]");
            var text = string.Join(", ", parts);
            if ((string?)row["notes"] is { Length: > 0 } n) text += $"\nNotes: {n}";
            if (imageBar.Count > 0) text += $"\nAttached images: {imageBar.Count}";
            return text;
        }

        string? ValidateNumber(string raw, out double value)
        {
            value = 0;
            var trimmed = raw.Trim();
            if (string.IsNullOrEmpty(trimmed)) return "Enter a number.";
            if (!double.TryParse(trimmed, NumberStyles.Float, CultureInfo.InvariantCulture, out value) || !double.IsFinite(value))
                return "Enter a finite number.";
            if (value < numMin || value > numMax)
                return $"Value must be between {numMin.ToString(CultureInfo.InvariantCulture)} and {numMax.ToString(CultureInfo.InvariantCulture)}.";
            if (numStep is > 0 and { } s)
            {
                var ratio = (value - numMin) / s;
                if (!double.IsFinite(ratio) || Math.Abs(ratio - Math.Round(ratio)) > 1e-9)
                    return $"Value must align with step {s.ToString(CultureInfo.InvariantCulture)} from {numMin.ToString(CultureInfo.InvariantCulture)}.";
            }
            return null;
        }
    }
}
