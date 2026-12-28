// Native modeless presentation of OpenClaude AskUserQuestionTool (Twigpine/openclaude @ 2fb88b8).
using System.Globalization;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static partial class AgentQuestions
{
    internal static Window Create(Window owner, string thread, JsonObject view, Action<JsonObject?> complete)
    {
        var controller = new Controller(owner, thread, view, complete);
        return controller.Window;
    }

    internal static TextBox DraftSource(string text) =>
        AgentInterviewCommon.ExactSourceBox(text, "PlanDraftPreview", "Current plan draft source");

    internal static UIElement OptionPreview(string text, bool highlight, bool html, bool source, string id) =>
        AgentInterviewCommon.InertPreview(text, highlight, html, source, id, fixedPitch: true);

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
        readonly AgentAttachments sharedAttachments = new();
        readonly Action<JsonObject?> finish;

        readonly StackPanel navBar = new() { Orientation = Orientation.Horizontal };
        readonly TextBlock validationBanner = AgentInterviewCommon.ErrorText("QuestionsValidationError");
        readonly TextBlock skipNotice = AgentInterviewCommon.Text("", muted: true);
        readonly ContentControl pageHost = new();
        readonly Border editorOverlay = new() { Visibility = Visibility.Collapsed, Padding = new Thickness(16) };
        readonly TextBox editorBox = AgentInterviewCommon.ExactSourceBox("", "InlineEditorBox", "Expanded text editor", readOnly: false);
        readonly TextBlock editorTitle = AgentInterviewCommon.Text("", bold: true);
        Action<string>? editorApply;
        UIElement? editorReturnFocus;

        readonly Button cancelBtn;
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
                    pages.Add(new QuestionPage(this, i, q, sharedAttachments));
            }
            hasReviewTab = !(pages.Count == 1 && pages[0].IsSingleSelectChoice);

            cancelBtn = AgentInterviewCommon.LiteralButton("Cancel", "QuestionsCancel", "Cancel and decline");
            backBtn = AgentInterviewCommon.LiteralButton("← Back", "QuestionsBack", "Previous question");
            nextBtn = AgentInterviewCommon.LiteralButton("Next →", "QuestionsNext", "Next question");
            skipBtn = AgentInterviewCommon.LiteralButton("Skip", "QuestionsSkip", "Skip current question");
            submitBtn = AgentInterviewCommon.LiteralButton(hasReviewTab ? "Submit answers" : "Send answer", "QuestionsSubmit", hasReviewTab ? "Submit answers" : "Send answer");

            BuildLayout();
            WireKeyboard();
            var initialPage = RestoreRetryState(view);
            NavigateTo(initialPage);
        }

        int RestoreRetryState(JsonObject view)
        {
            if ((string?)view["validationError"] is { Length: > 0 } err)
                AgentInterviewCommon.SetError(validationBanner, err);

            if (view["retry"] is not JsonObject retry) return 0;
            var outcome = (string?)retry["outcome"];
            if (retry["rows"] is JsonArray retryRows)
            {
                for (var i = 0; i < pages.Count && i < retryRows.Count; i++)
                    pages[i].RestoreFromRow(retryRows[i], allowSingleSkip: !hasReviewTab && outcome == "submit");
            }
            for (var i = 0; i < pages.Count; i++)
                if (pages[i].ValidateForSubmit(out _, out _) is not null) return i;
            return hasReviewTab ? pages.Count : 0;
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

            if (planning)
                stack.Children.Add(string.IsNullOrEmpty(planText)
                    ? AgentInterviewCommon.Text($"Planning: {planPath} — No plan draft yet.", muted: true)
                    : BuildPlanDraftExpander());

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
            validationBanner.Margin = new Thickness(0, 8, 0, 0);
            stack.Children.Add(validationBanner);
            skipNotice.Margin = new Thickness(0, 6, 0, 0);
            skipNotice.Visibility = Visibility.Collapsed;
            AutomationProperties.SetAutomationId(skipNotice, "QuestionsSkipNotice");
            stack.Children.Add(skipNotice);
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
                Child = DraftSource(planText),
            };
            toggle.Click += (_, _) =>
            {
                var show = draftBox.Visibility != Visibility.Visible;
                draftBox.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
                AutomationProperties.SetName(toggle, show ? "Hide current plan draft" : "Show current plan draft");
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
                    if (AgentInterviewCommon.IsTextInputFocused())
                    {
                        e.Handled = true;
                        if (currentIndex >= pages.Count || !pages[currentIndex].TryExitTextInputToChoices())
                        {
                            if (currentIndex < navChips.Count) navChips[currentIndex].Focus();
                            else cancelBtn.Focus();
                        }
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
                pages[currentIndex].MarkSkipped();
                ClearValidationBanner();
                if (currentIndex < navChips.Count - 1) NavigateTo(currentIndex + 1);
                else RefreshState();
            }
        }

        internal void ClearValidationBanner()
        {
            if (!string.IsNullOrEmpty(validationBanner.Text))
                AgentInterviewCommon.SetError(validationBanner, "");
        }

        UIElement BuildReviewPage()
        {
            var stack = new StackPanel();
            stack.Children.Add(AgentInterviewCommon.Text("Review your answers", bold: true, fontSize: 15));
            var unansweredCount = pages.Count(p => !p.HasValidAnswer);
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
                var mark = pages[i].HasValidAnswer ? "✓ " : (pages[i].ExplicitlySkipped ? "⊘ " : "");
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
            var singleSkipped = !hasReviewTab && pages.Count == 1 && pages[0].ExplicitlySkipped;
            skipNotice.Text = singleSkipped ? "Question skipped. Click Send answer to submit as unanswered, or select an option." : "";
            skipNotice.Visibility = singleSkipped ? Visibility.Visible : Visibility.Collapsed;
            submitBtn.IsEnabled = hasReviewTab
                ? currentIndex == pages.Count
                : pages.Count == 1 && (pages[0].HasValidAnswer || pages[0].ExplicitlySkipped);
        }

        void SubmitOutcome(string outcome)
        {
            var validated = new List<(QuestionPage Page, QuestionPage.PreparedRow? Prepared)>(pages.Count);
            for (var i = 0; i < pages.Count; i++)
            {
                var err = pages[i].ValidateForSubmit(out var prepared, out _);
                if (err is not null)
                {
                    AgentInterviewCommon.SetError(validationBanner, err);
                    if (currentIndex != i) NavigateTo(i);
                    return;
                }
                validated.Add((pages[i], prepared));
            }

            // Serialize images only after every validation check passes.
            var rows = new JsonArray();
            foreach (var (page, prepared) in validated)
                rows.Add(prepared is null ? null : page.SerializeRow(prepared));

            finish(new JsonObject { ["outcome"] = outcome, ["rows"] = rows });
        }

        internal bool HighlightCode { get => highlightCode; set { highlightCode = value; foreach (var p in pages) p.RefreshPreview(); } }
        internal bool IsHtmlFormat => isHtmlFormat;
        internal string Provider => provider;
    }
}
