// Native modeless presentation of OpenClaude EnterPlanMode / ExitPlanModeV2 (Twigpine/openclaude @ 2fb88b8).
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;

namespace Reframe.Shell;

static class AgentPlanReview
{
    public static Window Create(Window owner, string thread, JsonObject view, Action<JsonObject?> complete, Action? sendAudit = null)
    {
        var controller = new Controller(owner, thread, view, complete, sendAudit);
        return controller.Window;
    }

    sealed class Controller
    {
        readonly JsonObject view;
        readonly string action;
        readonly string plan;
        readonly string path;
        readonly string provider;
        readonly string author;
        readonly JsonArray allowedPrompts;
        readonly bool canClear;
        readonly long? usedPercent;
        readonly bool edited;
        readonly string? reason;
        readonly bool isEmptyPlan;
        readonly Action<JsonObject?> finish;
        readonly Action? sendAudit;

        readonly ContentControl viewHost = new();
        TextBox? draftEditor;
        TextBlock? editError;
        TextBox? feedbackBox;
        TextBlock? feedbackError;
        InterviewImageBar? imageBar;
        Button? reviseBtn;
        ContentControl? planBodyHost;
        CheckBox? highlightToggle;
        CheckBox? sourceToggle;
        bool inEditMode;
        bool draftTouchedInReviewEdit;
        bool auditSent;
        bool highlightCode = true;

        public Window Window { get; }

        public Controller(Window owner, string thread, JsonObject view, Action<JsonObject?> complete, Action? sendAudit)
        {
            this.view = view;
            this.sendAudit = sendAudit;
            action = (string?)view["action"] ?? "review";
            plan = (string?)view["plan"] ?? "";
            path = (string?)view["path"] ?? "session://plan.md";
            provider = (string?)view["provider"] ?? "claude";
            author = (string?)view["author"] ?? "";
            allowedPrompts = view["allowedPrompts"] as JsonArray ?? [];
            canClear = (bool?)view["canClear"] == true;
            usedPercent = (long?)view["usedPercent"];
            edited = (bool?)view["edited"] == true;
            reason = (string?)view["reason"];
            isEmptyPlan = string.IsNullOrWhiteSpace(plan);

            var title = action switch
            {
                "enter" => $"Enter Plan Mode — {thread}",
                "edit" => $"Edit Plan Draft — {thread}",
                "audit-preview" => $"Plan Audit Preview — {thread}",
                _ => $"Plan Review — {thread}",
            };
            Window = AgentInterviewCommon.CreateWindow(owner, title, 820, 680, 500, 400, "AgentPlanReviewWindow");
            finish = AgentInterviewCommon.AttachCompletion(Window, complete);

            Window.Content = viewHost;
            var retryDraft = (string?)view["draft"];
            var saveError = (string?)view["saveError"];
            if (action == "audit-preview") viewHost.Content = BuildAuditPreview();
            else if (action == "leave")
            {
                var panel = new StackPanel { Margin = new Thickness(18) };
                panel.Children.Add(AgentInterviewCommon.Text($"{reason}\nLeave plan mode without approving implementation?"));
                var leave = AgentInterviewCommon.LiteralButton("Leave without approval", "PlanConfirmLeave", "Leave without approval");
                leave.Click += (_, _) => finish(new JsonObject { ["outcome"] = "leave" });
                panel.Children.Add(leave);
                var cancel = AgentInterviewCommon.LiteralButton("Cancel", "PlanCancelLeave", "Stay in plan mode");
                cancel.Click += (_, _) => finish(null);
                panel.Children.Add(cancel);
                viewHost.Content = panel;
            }
            else if (action == "enter") viewHost.Content = BuildEnterView();
            else if (action == "edit" || retryDraft is not null || !string.IsNullOrWhiteSpace(saveError))
                ShowDraftEditor(retryDraft ?? plan, saveError, dirtyFromStart: action == "review" && (retryDraft is not null || !string.IsNullOrWhiteSpace(saveError)));
            else ShowReviewView();

            WireKeyboard();
        }

        UIElement BuildAuditPreview()
        {
            var panel = new DockPanel { Margin = new Thickness(16) };
            var automatic = (bool?)view["automatic"] == true;
            var title = AgentInterviewCommon.Text($"{view["role"]} · {provider} / {author} · request {view["attempt"]}\nOnly the packet below is shared. No tools or implementation permission.", bold: true);
            DockPanel.SetDock(title, Dock.Top);
            panel.Children.Add(title);
            var actions = new WrapPanel { Margin = new Thickness(0, 10, 0, 0) };
            var cancel = AgentInterviewCommon.LiteralButton("Cancel audit", "PlanAuditCancel", "Cancel audit");
            cancel.Margin = new Thickness(0, 0, 8, 0);
            cancel.Click += (_, _) => finish(null);
            actions.Children.Add(cancel);
            var status = AgentInterviewCommon.Text(
                automatic ? "Automatic review · Cancel audit or close to stop this review." : "",
                muted: true);
            status.VerticalAlignment = VerticalAlignment.Center;
            status.Margin = new Thickness(8, 0, 0, 0);
            AutomationProperties.SetAutomationId(status, "PlanAuditStatus");
            if (!automatic)
            {
                var send = AgentInterviewCommon.LiteralButton("Send this packet", "PlanAuditSend", "Send this packet for advisory review");
                send.Click += (_, _) =>
                {
                    if (auditSent) return;
                    auditSent = true;
                    send.IsEnabled = false;
                    status.Text = "Packet sent. Review in progress… Cancel audit or close to cancel this review.";
                    sendAudit?.Invoke();
                };
                actions.Children.Add(send);
            }
            actions.Children.Add(status);
            DockPanel.SetDock(actions, Dock.Bottom);
            panel.Children.Add(actions);
            panel.Children.Add(AgentInterviewCommon.ExactSourceBox((string?)view["packet"] ?? "", "PlanAuditPacket", "Exact outbound packet", readOnly: true));
            return panel;
        }

        UIElement BuildAuditTab()
        {
            var panel = new DockPanel { Margin = new Thickness(6) };
            var controls = new StackPanel();
            var settings = view["auditSettings"] as JsonObject;
            controls.Children.Add(AgentInterviewCommon.Text($"Effective mode: {settings?["effective"]} · Advisory only. Audit and revise can save up to three revisions.\nUse /plan audit-inputs criteria.md | source.rs before submission to choose evidence."));
            foreach (var scope in new[] { "project", "thread" })
            {
                var row = new WrapPanel { Margin = new Thickness(0, 6, 0, 2) };
                var options = new ComboBox { ItemsSource = scope == "project" ? new[] { "manual", "audit", "audit-and-revise" } : new[] { "inherit", "manual", "audit", "audit-and-revise" }, SelectedItem = (string?)settings?[scope], MinWidth = 160 };
                AutomationProperties.SetAutomationId(options, "PlanMode_" + scope);
                row.Children.Add(options);
                var save = AgentInterviewCommon.LiteralButton("Save " + scope + " mode", "PlanModeSave_" + scope, "Save " + scope + " mode");
                save.Click += (_, _) => { if (!HasPendingInput && options.SelectedItem is string mode) finish(new JsonObject { ["outcome"] = "audit-mode", ["scope"] = scope, ["mode"] = mode }); };
                row.Children.Add(save);
                controls.Children.Add(row);
            }
            var buttons = new WrapPanel { Margin = new Thickness(0, 8, 0, 8) };
            foreach (var (label, key) in new[] { ("Audit", "audit"), ("Audit and revise", "audit-and-revise") })
            {
                var button = AgentInterviewCommon.LiteralButton(label, "Plan_" + key, label);
                button.Click += (_, _) => { if (!HasPendingInput) finish(new JsonObject { ["outcome"] = key }); };
                buttons.Children.Add(button);
            }
            controls.Children.Add(buttons);
            controls.Children.Add(AgentInterviewCommon.Text("Clear feedback and attachments before changing settings or starting review."));
            DockPanel.SetDock(controls, Dock.Top);
            panel.Children.Add(controls);
            panel.Children.Add(AgentInterviewCommon.ExactSourceBox((string?)view["auditReport"] ?? "", "PlanAuditReport", "Independent review findings", readOnly: true));
            return panel;
        }

        bool HasPendingInput => !string.IsNullOrEmpty(feedbackBox?.Text) || imageBar?.Count > 0;

        UIElement BuildEnterView()
        {
            var dock = new DockPanel { Margin = new Thickness(18) };

            var footer = new WrapPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 14, 0, 0) };
            var cancelBtn = AgentInterviewCommon.LiteralButton("No, stay out of plan mode", "PlanEnterCancel", "Decline entering plan mode");
            cancelBtn.Margin = new Thickness(0, 4, 8, 0);
            cancelBtn.Click += (_, _) => finish(new JsonObject { ["outcome"] = "decline" });

            var enterBtn = AgentInterviewCommon.LiteralButton("Yes, enter plan mode", "PlanEnterConfirm", "Enter plan mode");
            enterBtn.Margin = new Thickness(0, 4, 0, 0);
            enterBtn.Click += (_, _) => finish(new JsonObject { ["outcome"] = "enter" });

            footer.Children.Add(cancelBtn);
            footer.Children.Add(enterBtn);
            DockPanel.SetDock(footer, Dock.Bottom);
            dock.Children.Add(footer);

            var body = new StackPanel();
            body.Children.Add(AgentInterviewCommon.Text("Enter Plan Mode?", bold: true, fontSize: 16));
            body.Children.Add(Spacer(8));
            body.Children.Add(AgentInterviewCommon.Text(
                "Plan mode restricts the agent to read-only exploration, analyzing patterns, designing a strategy, and presenting a plan for your review. No files will be modified until you explicitly approve a plan."));
            body.Children.Add(Spacer(8));
            body.Children.Add(AgentInterviewCommon.Text(
                "Declining or closing this window does not grant execution permission.", muted: true));
            if (!string.IsNullOrWhiteSpace(reason))
            {
                body.Children.Add(Spacer(8));
                body.Children.Add(AgentInterviewCommon.Text(reason, muted: true));
            }
            dock.Children.Add(new ScrollViewer { Content = body, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
            return dock;
        }

        void ShowReviewView()
        {
            inEditMode = false;
            var dock = new DockPanel { Margin = new Thickness(16) };

            var header = new ScrollViewer { Content = BuildReviewHeader(), MaxHeight = 115, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
            DockPanel.SetDock(header, Dock.Top);
            dock.Children.Add(header);

            var bottom = BuildReviewBottom();
            DockPanel.SetDock(bottom, Dock.Bottom);
            dock.Children.Add(bottom);

            var bodyPanel = new DockPanel();
            if (!isEmptyPlan)
            {
                var viewBar = new WrapPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 4, 0, 4) };
                var lineCount = plan.Split('\n').Length;
                var meta = AgentInterviewCommon.Text($"Draft ({lineCount} line{(lineCount == 1 ? "" : "s")})", bold: true);
                meta.Margin = new Thickness(0, 0, 12, 0);

                highlightToggle = new CheckBox { Content = AgentInterviewCommon.Text("Highlight"), IsChecked = highlightCode, Margin = new Thickness(0, 0, 12, 0) };
                AutomationProperties.SetAutomationId(highlightToggle, "PlanPreviewHighlight");
                AgentInterviewCommon.OnToggle(highlightToggle, value => { highlightCode = value; RefreshPlanBody(); });

                sourceToggle = new CheckBox { Content = AgentInterviewCommon.Text("Exact source (with trailing lines)"), IsChecked = false };
                AutomationProperties.SetAutomationId(sourceToggle, "PlanPreviewSource");
                AgentInterviewCommon.OnToggle(sourceToggle, _ => RefreshPlanBody());

                viewBar.Children.Add(meta);
                viewBar.Children.Add(highlightToggle);
                viewBar.Children.Add(sourceToggle);
                DockPanel.SetDock(viewBar, Dock.Top);
                bodyPanel.Children.Add(viewBar);

                planBodyHost = new ContentControl();
                var border = new Border { BorderThickness = new Thickness(1), BorderBrush = SystemColors.ActiveBorderBrush, Child = planBodyHost };
                bodyPanel.Children.Add(border);
                RefreshPlanBody();
            }
            else
            {
                var emptyNotice = AgentInterviewCommon.Text(
                    "The plan draft is empty. You cannot approve or clear context on an empty plan. You can edit the draft, keep planning with feedback, leave plan mode without approval, or cancel.",
                    bold: true);
                emptyNotice.Margin = new Thickness(0, 10, 0, 10);
                AutomationProperties.SetAutomationId(emptyNotice, "PlanEmptyNotice");
                bodyPanel.Children.Add(emptyNotice);
            }

            if (isEmptyPlan) dock.Children.Add(bodyPanel);
            else
            {
                var tabs = new TabControl();
                tabs.Items.Add(new TabItem { Header = "Proposal", Content = bodyPanel });
                tabs.Items.Add(new TabItem { Header = $"Independent review · {view["auditSettings"]?["effective"]}", Content = BuildAuditTab() });
                tabs.SelectionChanged += (_, _) => bottom.Visibility = tabs.SelectedIndex == 0 ? Visibility.Visible : Visibility.Collapsed;
                tabs.SelectedIndex = string.IsNullOrEmpty((string?)view["auditReport"]) ? 0 : 1;
                bottom.Visibility = tabs.SelectedIndex == 0 ? Visibility.Visible : Visibility.Collapsed;
                dock.Children.Add(tabs);
            }
            viewHost.Content = dock;
            RefreshReviewButtons();
        }

        UIElement BuildReviewHeader()
        {
            var stack = new StackPanel { Margin = new Thickness(0, 0, 0, 8) };
            var metaParts = new List<string> { $"Path: {path}" };
            if (!string.IsNullOrWhiteSpace(author)) metaParts.Add($"Author: {author}");
            if (edited) metaParts.Add("Edited by user");
            var metaLine = AgentInterviewCommon.Text(string.Join("  ·  ", metaParts), bold: true);
            AutomationProperties.SetAutomationId(metaLine, "PlanReviewMeta");
            stack.Children.Add(metaLine);

            var permNotice = AgentInterviewCommon.Text(
                "Advisory only: approving a plan does not grant new tool privileges or change your permission policy. Alternate permission modes are unavailable here; Shift+Tab moves focus backwards only.",
                muted: true);
            permNotice.Margin = new Thickness(0, 4, 0, 0);
            AutomationProperties.SetAutomationId(permNotice, "PlanPermissionNotice");
            stack.Children.Add(permNotice);

            if (!string.IsNullOrWhiteSpace(reason))
            {
                var reasonLine = AgentInterviewCommon.Text(reason, muted: true);
                reasonLine.Margin = new Thickness(0, 4, 0, 0);
                AutomationProperties.SetAutomationId(reasonLine, "PlanReviewReason");
                stack.Children.Add(reasonLine);
            }

            if (allowedPrompts.Count > 0)
            {
                var adv = new StackPanel { Margin = new Thickness(0, 6, 0, 0) };
                adv.Children.Add(AgentInterviewCommon.Text("Requested permissions (advisory only — not granted by approval):", bold: true));
                foreach (var item in allowedPrompts)
                {
                    var text = item is JsonObject obj
                        ? $"{(string?)obj["tool"] ?? "Bash"}: {(string?)obj["prompt"] ?? obj.ToJsonString()}"
                        : item?.ToString() ?? "";
                    if (!string.IsNullOrWhiteSpace(text))
                        adv.Children.Add(AgentInterviewCommon.Text($"• {text}", muted: true));
                }
                stack.Children.Add(adv);
            }
            return stack;
        }

        UIElement BuildReviewBottom()
        {
            var stack = new StackPanel { Margin = new Thickness(0, 10, 0, 0) };

            stack.Children.Add(AgentInterviewCommon.Text("Feedback (optional for approve; required with or without images for Keep planning):", muted: true));
            feedbackBox = new TextBox
            {
                AcceptsReturn = true,
                TextWrapping = TextWrapping.Wrap,
                MinHeight = 48,
                MaxHeight = 110,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
                Margin = new Thickness(0, 4, 0, 4),
            };
            AutomationProperties.SetAutomationId(feedbackBox, "PlanFeedbackInput");
            AutomationProperties.SetName(feedbackBox, "Plan review feedback");
            feedbackError = AgentInterviewCommon.ErrorText("PlanFeedbackError");
            feedbackError.Margin = new Thickness(0, 2, 0, 4);
            feedbackBox.TextChanged += (_, _) =>
            {
                AgentInterviewCommon.SetError(feedbackError, ValidateFeedback(feedbackBox.Text));
                RefreshReviewButtons();
            };
            stack.Children.Add(feedbackBox);
            stack.Children.Add(feedbackError);

            imageBar = new InterviewImageBar(provider, "PlanReview", () =>
            {
                if (feedbackError is not null && imageBar?.Count == 0 && ValidateFeedback(feedbackBox?.Text ?? "") is null)
                    AgentInterviewCommon.SetError(feedbackError, "");
                RefreshReviewButtons();
            });
            imageBar.AttachPasteHandler(feedbackBox);
            stack.Children.Add(imageBar.Root);
            stack.Children.Add(AgentInterviewCommon.Text("Attached images are sent only with Keep planning (revise).", muted: true));

            var actions = new WrapPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 10, 0, 0) };

            var cancelBtn = AgentInterviewCommon.LiteralButton("Cancel", "PlanReviewCancel", "Cancel review");
            cancelBtn.Margin = new Thickness(0, 4, 8, 0);
            cancelBtn.Click += (_, _) => finish(null);
            actions.Children.Add(cancelBtn);

            var editBtn = AgentInterviewCommon.LiteralButton("Edit draft (Ctrl+G)", "PlanReviewEdit", "Edit plan draft");
            editBtn.Margin = new Thickness(0, 4, 8, 0);
            editBtn.Click += (_, _) => ShowDraftEditor();
            actions.Children.Add(editBtn);

            var leaveBtn = AgentInterviewCommon.LiteralButton("Leave without approval", "PlanReviewLeave", "Leave plan mode without approval");
            leaveBtn.Margin = new Thickness(0, 4, 8, 0);
            leaveBtn.Click += (_, _) =>
            {
                if (HasPendingInput)
                {
                    if (feedbackError is not null) AgentInterviewCommon.SetError(feedbackError, "Clear feedback and attachments before leaving without approval.");
                    feedbackBox?.Focus();
                    return;
                }
                finish(new JsonObject { ["outcome"] = "leave" });
            };
            actions.Children.Add(leaveBtn);

            reviseBtn = AgentInterviewCommon.LiteralButton("Keep planning (revise)", "PlanReviewRevise", "Keep planning and revise");
            reviseBtn.Margin = new Thickness(0, 4, 8, 0);
            reviseBtn.Click += (_, _) => SubmitRevise();
            actions.Children.Add(reviseBtn);

            if (!isEmptyPlan)
            {
                var approveBtn = AgentInterviewCommon.LiteralButton("Approve plan", "PlanReviewApprove", "Approve plan");
                approveBtn.Margin = new Thickness(0, 4, canClear ? 8 : 0, 0);
                approveBtn.Click += (_, _) => SubmitApprove(clear: false);
                actions.Children.Add(approveBtn);

                if (canClear)
                {
                    var label = usedPercent is { } pct ? $"Approve & clear context ({pct}% used)" : "Approve & clear context";
                    var clearBtn = AgentInterviewCommon.LiteralButton(label, "PlanReviewClear", "Approve plan and clear context");
                    clearBtn.Margin = new Thickness(0, 4, 0, 0);
                    clearBtn.Click += (_, _) => SubmitApprove(clear: true);
                    actions.Children.Add(clearBtn);
                }
            }

            stack.Children.Add(actions);
            return stack;
        }

        void ShowDraftEditor(string? initialText = null, string? initialError = null, bool dirtyFromStart = false)
        {
            if (initialText is null && initialError is null && HasPendingInput)
            {
                if (feedbackError is not null) AgentInterviewCommon.SetError(feedbackError, "Clear feedback and attachments before editing the draft.");
                feedbackBox?.Focus();
                return;
            }
            inEditMode = true;
            draftTouchedInReviewEdit = dirtyFromStart;
            var dock = new DockPanel { Margin = new Thickness(16) };

            var top = new StackPanel { Margin = new Thickness(0, 0, 0, 8) };
            top.Children.Add(AgentInterviewCommon.Text($"Edit draft — {path}", bold: true, fontSize: 15));
            top.Children.Add(AgentInterviewCommon.Text("Saving persists the draft and requests a fresh review before any approval.", muted: true));
            editError = AgentInterviewCommon.ErrorText("PlanEditError");
            editError.Margin = new Thickness(0, 6, 0, 0);
            AgentInterviewCommon.SetError(editError, initialError);
            top.Children.Add(editError);
            DockPanel.SetDock(top, Dock.Top);
            dock.Children.Add(top);

            var footer = new WrapPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 10, 0, 0) };
            var cancelEdit = AgentInterviewCommon.LiteralButton(action == "edit" ? "Cancel" : "Back to review", "PlanEditCancel", "Cancel draft edit");
            cancelEdit.Margin = new Thickness(0, 4, 8, 0);
            cancelEdit.Click += (_, _) => LeaveDraftEditor();

            var saveBtn = AgentInterviewCommon.LiteralButton("Save draft", "PlanEditSave", "Save plan draft");
            saveBtn.Margin = new Thickness(0, 4, 0, 0);
            saveBtn.Click += (_, _) => TrySaveDraft();

            footer.Children.Add(cancelEdit);
            footer.Children.Add(saveBtn);
            DockPanel.SetDock(footer, Dock.Bottom);
            dock.Children.Add(footer);

            draftEditor = AgentInterviewCommon.ExactSourceBox(initialText ?? plan, "PlanDraftEditor", "Plan draft text editor", readOnly: false);
            draftEditor.TextChanged += (_, _) =>
            {
                if (action == "review") draftTouchedInReviewEdit = true;
                if (editError is not null && !string.IsNullOrEmpty(editError.Text))
                    AgentInterviewCommon.SetError(editError, "");
            };
            dock.Children.Add(draftEditor);
            viewHost.Content = dock;
            draftEditor.Focus();
            draftEditor.CaretIndex = draftEditor.Text.Length;
        }

        void LeaveDraftEditor()
        {
            if (action == "edit") finish(null);
            else if (draftTouchedInReviewEdit) finish(new JsonObject { ["outcome"] = "invalidate" });
            else ShowReviewView();
        }

        void TrySaveDraft()
        {
            var normalized = AgentInterviewCommon.NormalizeLineEndings(draftEditor?.Text ?? "");
            var error = ValidateDraft(normalized);
            if (error is not null)
            {
                if (editError is not null) AgentInterviewCommon.SetError(editError, error);
                draftEditor?.Focus();
                return;
            }
            finish(new JsonObject { ["outcome"] = "save", ["plan"] = normalized });
        }

        string? ValidateDraft(string normalized)
        {
            if (string.IsNullOrWhiteSpace(normalized))
                return "The draft is empty. Write a plan before saving.";
            if (normalized == AgentInterviewCommon.NormalizeLineEndings(plan))
                return "The draft is unchanged. Edit the draft before saving, or go back.";
            var bytes = AgentInterviewCommon.Utf8ByteCount(normalized);
            if (bytes > AgentInterviewCommon.MaxPlanBytes)
                return $"Draft is {bytes:N0} UTF-8 bytes; the limit is {AgentInterviewCommon.MaxPlanBytes:N0} bytes (32 KiB). Shorten it before saving.";
            if (AgentInterviewCommon.FindUnsafeDisplayCharLine(normalized) is { } badLine)
                return $"Line {badLine} contains unsupported control or text-direction characters. Remove them before saving.";
            return null;
        }

        static string? ValidateFeedback(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return null;
            var normalized = AgentInterviewCommon.NormalizeLineEndings(raw);
            var bytes = AgentInterviewCommon.Utf8ByteCount(normalized);
            if (bytes > AgentInterviewCommon.MaxFeedbackBytes)
                return $"Feedback is {bytes:N0} UTF-8 bytes; the limit is {AgentInterviewCommon.MaxFeedbackBytes:N0} bytes (8 KiB). Shorten it before sending.";
            if (AgentInterviewCommon.ContainsUnsafeDisplayChar(normalized))
                return "Feedback contains unsupported control or text-direction characters. Remove them before sending.";
            return null;
        }

        void RefreshPlanBody()
        {
            if (planBodyHost is null) return;
            planBodyHost.Content = AgentInterviewCommon.InertPreview(
                plan,
                highlightCode,
                isHtmlFormat: false,
                showSource: sourceToggle?.IsChecked == true,
                "PlanBodyContent");
        }

        void RefreshReviewButtons()
        {
            if (reviseBtn is null) return;
            var hasFeedback = !string.IsNullOrWhiteSpace(feedbackBox?.Text);
            var hasImages = (imageBar?.Count ?? 0) > 0;
            reviseBtn.IsEnabled = hasFeedback || hasImages;
        }

        void SubmitRevise()
        {
            var rawFeedback = feedbackBox?.Text ?? "";
            var err = ValidateFeedback(rawFeedback);
            if (err is not null)
            {
                if (feedbackError is not null) AgentInterviewCommon.SetError(feedbackError, err);
                feedbackBox?.Focus();
                return;
            }
            var feedback = AgentInterviewCommon.NormalizeLineEndings(rawFeedback);
            var images = imageBar?.ToBase64Array();
            if (string.IsNullOrWhiteSpace(feedback) && images is null) return;
            var reply = new JsonObject { ["outcome"] = "revise" };
            if (!string.IsNullOrEmpty(feedback)) reply["feedback"] = feedback;
            if (images is not null) reply["images"] = images;
            finish(reply);
        }

        void SubmitApprove(bool clear)
        {
            if (isEmptyPlan) return;
            if (imageBar?.Count > 0)
            {
                if (feedbackError is not null) AgentInterviewCommon.SetError(feedbackError, "Remove attached images before approving; images are sent only with Keep planning (revise).");
                return;
            }
            var rawFeedback = feedbackBox?.Text ?? "";
            var err = ValidateFeedback(rawFeedback);
            if (err is not null)
            {
                if (feedbackError is not null) AgentInterviewCommon.SetError(feedbackError, err);
                feedbackBox?.Focus();
                return;
            }
            var feedback = AgentInterviewCommon.NormalizeLineEndings(rawFeedback);
            var reply = new JsonObject { ["outcome"] = clear ? "clear" : "approve" };
            if (!string.IsNullOrEmpty(feedback)) reply["feedback"] = feedback;
            finish(reply);
        }

        void WireKeyboard()
        {
            Window.PreviewKeyDown += (_, e) =>
            {
                if (e.Key == Key.G && Keyboard.Modifiers == ModifierKeys.Control && action == "review" && !inEditMode)
                {
                    e.Handled = true;
                    ShowDraftEditor();
                    return;
                }
                if (e.Key == Key.Escape)
                {
                    e.Handled = true;
                    if (inEditMode) LeaveDraftEditor();
                    else finish(null);
                }
            };
        }

        static UIElement Spacer(double height) => new Border { Height = height };
    }
}
