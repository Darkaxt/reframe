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
    sealed class QuestionPage
    {
        readonly Controller owner;
        readonly int index;
        readonly string kind;
        readonly bool multiSelect;
        readonly bool hasPreview;
        readonly List<JsonObject> options = [];
        readonly List<ToggleButton> choiceButtons = [];
        readonly List<ToggleButton> navigableChoices = [];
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
        int focusedNavIndex;
        bool suppressEditTracking;

        internal sealed record PreparedRow(
            string AnswerText,
            List<int>? Selected,
            string? Other,
            string? Notes,
            string? Value,
            int ImageCount);

        public string Header { get; }
        public string QuestionText { get; }
        public bool IsSingleSelectChoice => kind == "choice" && !multiSelect;
        public bool ExplicitlySkipped { get; private set; }
        public bool HasValidAnswer => ValidateForSubmit(out var prepared, out _) is null && prepared is not null;
        public FrameworkElement Root { get; }

        public QuestionPage(Controller owner, int index, JsonObject q, AgentAttachments sharedAttachments)
        {
            this.owner = owner;
            this.index = index;
            Header = (string?)q["header"] ?? $"Q{index + 1}";
            QuestionText = (string?)q["question"] ?? "";
            kind = (string?)q["kind"] ?? "choice";
            multiSelect = (bool?)q["multiSelect"] == true;
            imageBar = new InterviewImageBar(owner.Provider, $"Q{index}", OnUserEdited, sharedAttachments);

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

        void OnUserEdited()
        {
            if (suppressEditTracking) return;
            ExplicitlySkipped = false;
            owner.ClearValidationBanner();
            owner.RefreshState();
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
                Margin = new Thickness(0, 8, 0, 4),
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            };
            AutomationProperties.SetAutomationId(box, $"Q{index}_TextInput");
            AutomationProperties.SetName(box, $"Answer for {Header}");
            box.TextChanged += (_, _) => OnUserEdited();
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

            var box = new TextBox { Margin = new Thickness(0, 8, 0, 4) };
            AutomationProperties.SetAutomationId(box, $"Q{index}_NumberInput");
            AutomationProperties.SetName(box, $"Numeric answer for {Header}");
            errorBlock = AgentInterviewCommon.Text("", muted: true);
            AutomationProperties.SetAutomationId(errorBlock, $"Q{index}_NumberError");
            var err = errorBlock;
            box.TextChanged += (_, _) =>
            {
                var trimmed = box.Text.Trim();
                err.Text = string.IsNullOrEmpty(trimmed) ? "" : (ValidateNumber(trimmed, out _) ?? "");
                OnUserEdited();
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
                var btn = CreateChoiceButton(i, options[i], groupName);
                choiceButtons.Add(btn);
                navigableChoices.Add(btn);
                stack.Children.Add(btn);
            }

            otherBtn = multiSelect ? new CheckBox() : new RadioButton { GroupName = groupName };
            otherBtn.Content = AgentInterviewCommon.Text($"{options.Count + 1}. Other");
            otherBtn.Margin = new Thickness(0, 6, 0, 2);
            AutomationProperties.SetAutomationId(otherBtn, $"Q{index}_OtherToggle");
            AutomationProperties.SetName(otherBtn, "Other");
            var otherNavIndex = navigableChoices.Count;
            otherBtn.GotFocus += (_, _) => focusedNavIndex = otherNavIndex;
            navigableChoices.Add(otherBtn);

            otherInput = new TextBox { IsEnabled = false, Margin = new Thickness(22, 2, 0, 6) };
            AutomationProperties.SetAutomationId(otherInput, $"Q{index}_OtherInput");
            AutomationProperties.SetName(otherInput, "Other custom answer");
            var localOther = otherInput;
            otherBtn.Checked += (_, _) => { localOther.IsEnabled = true; OnUserEdited(); };
            otherBtn.Unchecked += (_, _) => { localOther.IsEnabled = false; OnUserEdited(); };
            otherInput.TextChanged += (_, _) => OnUserEdited();
            otherInput.PreviewKeyDown += (_, e) =>
            {
                if (e.Key == Key.Enter && Keyboard.Modifiers == ModifierKeys.None)
                {
                    e.Handled = true;
                    TryExitTextInputToChoices();
                }
            };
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
                var btn = CreateChoiceButton(i, options[i], groupName);
                choiceButtons.Add(btn);
                navigableChoices.Add(btn);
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
            AgentInterviewCommon.OnToggle(hlToggle, value =>
            {
                if (owner.HighlightCode != value) owner.HighlightCode = value;
            });
            srcToggle = new CheckBox { Content = AgentInterviewCommon.Text("Source"), IsChecked = owner.IsHtmlFormat };
            AutomationProperties.SetAutomationId(srcToggle, $"Q{index}_PreviewSource");
            AgentInterviewCommon.OnToggle(srcToggle, _ => RefreshPreview());
            bar.Children.Add(pMeta);
            if (!owner.IsHtmlFormat)
            {
                bar.Children.Add(hlToggle);
                bar.Children.Add(srcToggle);
            }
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
            btn.GotFocus += (_, _) =>
            {
                focusedOption = i;
                focusedNavIndex = i;
                RefreshPreview();
            };
            btn.Checked += (_, _) =>
            {
                focusedOption = i;
                focusedNavIndex = i;
                RefreshPreview();
                OnUserEdited();
            };
            btn.Unchecked += (_, _) => OnUserEdited();
            return btn;
        }

        TextBox BuildNotesBlock(Panel parent)
        {
            var row = new DockPanel { Margin = new Thickness(0, 8, 0, 2) };
            var expandBtn = AgentInterviewCommon.LiteralButton("Edit (Ctrl+G)", $"Q{index}_NotesExpand", "Expand notes editor");
            expandBtn.Padding = new Thickness(6, 1, 6, 1);
            DockPanel.SetDock(expandBtn, Dock.Right);
            row.Children.Add(expandBtn);
            row.Children.Add(AgentInterviewCommon.Text("Notes (optional, press n; Enter returns to choices, Ctrl+G for multiline)", muted: true));
            parent.Children.Add(row);

            var box = new TextBox { TextWrapping = TextWrapping.Wrap, AcceptsReturn = false, MinHeight = 42 };
            AutomationProperties.SetAutomationId(box, $"Q{index}_NotesInput");
            AutomationProperties.SetName(box, $"Notes for {Header}");
            box.TextChanged += (_, _) => OnUserEdited();
            box.PreviewKeyDown += (_, e) =>
            {
                if (e.Key == Key.Enter && Keyboard.Modifiers == ModifierKeys.None)
                {
                    e.Handled = true;
                    TryExitTextInputToChoices();
                }
            };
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
            previewHost.Content = OptionPreview(
                preview,
                owner.HighlightCode,
                owner.IsHtmlFormat,
                sourceToggle?.IsChecked == true,
                $"Q{index}_PreviewContent");
        }

        public bool TryExitTextInputToChoices()
        {
            if (choiceButtons.Count == 0) return false;
            choiceButtons[Math.Clamp(focusedOption, 0, choiceButtons.Count - 1)].Focus();
            return true;
        }

        bool IsChoiceNavScope()
        {
            var focused = Keyboard.FocusedElement;
            if (focused is null) return true;
            if (focused is ToggleButton tb && navigableChoices.Contains(tb)) return true;
            return focused is not ButtonBase;
        }

        void MoveChoiceFocus(int delta)
        {
            if (navigableChoices.Count == 0) return;
            focusedNavIndex = (focusedNavIndex + delta + navigableChoices.Count) % navigableChoices.Count;
            if (focusedNavIndex < choiceButtons.Count) focusedOption = focusedNavIndex;
            navigableChoices[focusedNavIndex].Focus();
            RefreshPreview();
        }

        public void HandleKeyDown(KeyEventArgs e)
        {
            if (navigableChoices.Count == 0) return;
            var ctrlNav = (e.Key == Key.N || e.Key == Key.P) && Keyboard.Modifiers == ModifierKeys.Control;
            var arrowNav = (e.Key == Key.Down || e.Key == Key.Up) && IsChoiceNavScope();
            if (e.Key == Key.Down && arrowNav || e.Key == Key.N && ctrlNav)
            {
                e.Handled = true;
                MoveChoiceFocus(+1);
            }
            else if (e.Key == Key.Up && arrowNav || e.Key == Key.P && ctrlNav)
            {
                e.Handled = true;
                MoveChoiceFocus(-1);
            }
            else if (e.Key == Key.Enter && Keyboard.Modifiers == ModifierKeys.None &&
                     Keyboard.FocusedElement is ToggleButton choice && navigableChoices.Contains(choice))
            {
                e.Handled = true;
                choice.IsChecked = multiSelect ? choice.IsChecked != true : true;
            }
            else if (e.Key == Key.Space && Keyboard.FocusedElement is not ButtonBase)
            {
                e.Handled = true;
                var idx = Math.Clamp(focusedNavIndex, 0, navigableChoices.Count - 1);
                var btn = navigableChoices[idx];
                btn.Focus();
                btn.IsChecked = multiSelect ? btn.IsChecked != true : true;
            }
        }

        public void HandleTextInput(TextCompositionEventArgs e)
        {
            if (e.Text == "j" && navigableChoices.Count > 0)
            {
                e.Handled = true;
                MoveChoiceFocus(+1);
                return;
            }
            if (e.Text == "k" && navigableChoices.Count > 0)
            {
                e.Handled = true;
                MoveChoiceFocus(-1);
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
                focusedNavIndex = digit;
                choiceButtons[digit].Focus();
                choiceButtons[digit].IsChecked = multiSelect ? choiceButtons[digit].IsChecked != true : true;
                RefreshPreview();
            }
            else if (digit == choiceButtons.Count && otherToggle is not null)
            {
                e.Handled = true;
                focusedNavIndex = choiceButtons.Count;
                otherToggle.Focus();
                otherToggle.IsChecked = multiSelect ? otherToggle.IsChecked != true : true;
                if (otherToggle.IsChecked == true) otherBox?.Focus();
            }
        }

        public void MarkSkipped()
        {
            suppressEditTracking = true;
            try
            {
                foreach (var btn in choiceButtons) btn.IsChecked = false;
                if (otherToggle is not null) otherToggle.IsChecked = false;
                if (otherBox is not null) { otherBox.Text = ""; otherBox.IsEnabled = false; }
                if (notesBox is not null) notesBox.Text = "";
                if (textBox is not null) textBox.Text = "";
                if (numberBox is not null) numberBox.Text = "";
                if (numberError is not null) numberError.Text = "";
                imageBar.Clear();
                ExplicitlySkipped = true;
            }
            finally
            {
                suppressEditTracking = false;
            }
        }

        public void RestoreFromRow(JsonNode? rowNode, bool allowSingleSkip)
        {
            suppressEditTracking = true;
            try
            {
                if (rowNode is null)
                {
                    if (allowSingleSkip) ExplicitlySkipped = true;
                    return;
                }
                if (rowNode is not JsonObject row) return;
                if (kind == "text")
                {
                    if (textBox is not null) textBox.Text = (string?)row["value"] ?? "";
                    imageBar.RestoreBase64Images(row["images"] as JsonArray);
                    return;
                }
                if (kind == "number")
                {
                    if (numberBox is not null) numberBox.Text = (string?)row["value"] ?? "";
                    imageBar.RestoreBase64Images(row["images"] as JsonArray);
                    return;
                }
                if (row["selected"] is JsonArray sel)
                {
                    foreach (var item in sel)
                    {
                        if ((int?)item is { } idx && idx >= 0 && idx < choiceButtons.Count)
                            choiceButtons[idx].IsChecked = true;
                    }
                }
                if ((string?)row["other"] is { Length: > 0 } other && otherToggle is not null && otherBox is not null)
                {
                    otherToggle.IsChecked = true;
                    otherBox.IsEnabled = true;
                    otherBox.Text = other;
                }
                if ((string?)row["notes"] is { Length: > 0 } notes && notesBox is not null)
                    notesBox.Text = notes;
                imageBar.RestoreBase64Images(row["images"] as JsonArray);
            }
            finally
            {
                suppressEditTracking = false;
            }
        }

        public string? ValidateForSubmit(out PreparedRow? prepared, out bool hasOrphanOrInvalid)
        {
            prepared = null;
            hasOrphanOrInvalid = false;
            var imgCount = imageBar.Count;

            if (kind == "text")
            {
                var normalized = AgentInterviewCommon.NormalizeLineEndings(textBox?.Text ?? "");
                var val = normalized.Trim();
                if (string.IsNullOrEmpty(val))
                {
                    if (imgCount > 0)
                    {
                        hasOrphanOrInvalid = true;
                        return $"Question {index + 1} ({Header}) has attached image(s) without a text answer. Enter an answer or remove them / Skip.";
                    }
                    return null;
                }
                if (AgentInterviewCommon.ContainsUnsafeDisplayChar(val))
                {
                    hasOrphanOrInvalid = true;
                    return $"Question {index + 1} ({Header}) contains unsupported control or text-direction characters.";
                }
                prepared = new PreparedRow(val, null, null, null, val, imgCount);
                return null;
            }

            if (kind == "number")
            {
                var raw = AgentInterviewCommon.NormalizeLineEndings(numberBox?.Text ?? "").Trim();
                if (string.IsNullOrEmpty(raw))
                {
                    if (imgCount > 0)
                    {
                        hasOrphanOrInvalid = true;
                        return $"Question {index + 1} ({Header}) has attached image(s) without a numeric answer. Enter a valid number or remove them / Skip.";
                    }
                    return null;
                }
                if (ValidateNumber(raw, out _) is { } numErr)
                {
                    hasOrphanOrInvalid = true;
                    return $"Question {index + 1} ({Header}): {numErr}";
                }
                var display = string.IsNullOrWhiteSpace(numUnit) ? raw : $"{raw} {numUnit.Trim()}";
                prepared = new PreparedRow(display, null, null, null, raw, imgCount);
                return null;
            }

            var selected = new List<int>();
            var labels = new List<string>();
            for (var i = 0; i < choiceButtons.Count; i++)
            {
                if (choiceButtons[i].IsChecked == true)
                {
                    selected.Add(i);
                    labels.Add((string?)options[i]["label"] ?? $"#{i + 1}");
                }
            }

            var otherChecked = otherToggle?.IsChecked == true;
            var rawOther = otherChecked ? AgentInterviewCommon.NormalizeLineEndings(otherBox?.Text ?? "").Trim() : null;
            if (string.IsNullOrEmpty(rawOther)) rawOther = null;
            if (rawOther is not null && AgentInterviewCommon.ContainsUnsafeDisplayChar(rawOther))
            {
                hasOrphanOrInvalid = true;
                return $"Question {index + 1} ({Header}) Other text contains unsupported control or text-direction characters.";
            }
            if (rawOther is not null) labels.Add(rawOther);

            var rawNotes = AgentInterviewCommon.NormalizeLineEndings(notesBox?.Text ?? "").Trim();
            if (string.IsNullOrEmpty(rawNotes)) rawNotes = null;
            if (rawNotes is not null && AgentInterviewCommon.ContainsUnsafeDisplayChar(rawNotes))
            {
                hasOrphanOrInvalid = true;
                return $"Question {index + 1} ({Header}) notes contain unsupported control or text-direction characters.";
            }

            var hasSelection = selected.Count > 0 || rawOther is not null || (!hasPreview && imgCount > 0);
            if (!hasSelection)
            {
                if (rawNotes is not null || imgCount > 0)
                {
                    hasOrphanOrInvalid = true;
                    return $"Question {index + 1} ({Header}) has notes or images without a selected option. Select an option or clear them / Skip.";
                }
                if (otherChecked)
                {
                    hasOrphanOrInvalid = true;
                    return $"Question {index + 1} ({Header}) has Other selected with blank text. Enter custom text, attach an image, or uncheck Other / Skip.";
                }
                return null;
            }

            if (!multiSelect && selected.Count + (rawOther is not null ? 1 : 0) > 1)
            {
                hasOrphanOrInvalid = true;
                return $"Question {index + 1} ({Header}) allows only one selection.";
            }

            if (labels.Count == 0 && imgCount > 0)
                labels.Add("[Other: attached image]");

            prepared = new PreparedRow(
                string.Join(", ", labels),
                selected,
                rawOther,
                rawNotes,
                null,
                imgCount);
            return null;
        }

        public JsonObject SerializeRow(PreparedRow prepared)
        {
            var images = imageBar.ToBase64Array();
            if (kind is "text" or "number")
            {
                var obj = new JsonObject { ["value"] = prepared.Value };
                if (images is not null) obj["images"] = images;
                return obj;
            }
            var sel = new JsonArray();
            if (prepared.Selected is not null)
                foreach (var idx in prepared.Selected) sel.Add(idx);
            var row = new JsonObject { ["selected"] = sel };
            if (prepared.Other is not null) row["other"] = prepared.Other;
            if (prepared.Notes is not null) row["notes"] = prepared.Notes;
            if (images is not null) row["images"] = images;
            return row;
        }

        public string SummaryText()
        {
            var err = ValidateForSubmit(out var prepared, out _);
            if (err is not null) return $"(incomplete — {err})";
            if (prepared is null) return ExplicitlySkipped ? "(unanswered — skipped)" : "(unanswered)";

            var text = prepared.AnswerText;
            if (prepared.Notes is not null) text += $"\nNotes: {prepared.Notes}";
            if (prepared.ImageCount > 0) text += $"\nAttached images: {prepared.ImageCount}";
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
