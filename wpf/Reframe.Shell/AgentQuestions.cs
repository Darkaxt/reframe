// Native presentation of OpenClaude AskUserQuestionTool (Twigpine/openclaude @ 2fb88b8).
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;

namespace Reframe.Shell;

static class AgentQuestions
{
    public static JsonArray? Show(Window owner, string thread, JsonArray questions)
    {
        var dialog = new Window
        {
            Owner = owner, Title = $"Questions — {thread}", Width = 680, Height = 620,
            MinWidth = 360, MinHeight = 280, WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };
        var panel = new DockPanel { Margin = new Thickness(18) };
        var footer = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 12, 0, 0) };
        var cancel = new Button { Content = "Decline", IsCancel = true, Padding = new Thickness(12, 6, 12, 6) };
        var submit = new Button { Content = "Send answers", IsEnabled = false, Padding = cancel.Padding, Margin = new Thickness(12, 0, 0, 0) };
        footer.Children.Add(cancel);
        footer.Children.Add(submit);
        DockPanel.SetDock(footer, Dock.Bottom);
        panel.Children.Add(footer);
        var body = new StackPanel();
        panel.Children.Add(new ScrollViewer { Content = body, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        dialog.Content = panel;
        var answers = new List<Func<JsonObject?>>();
        void Refresh() => submit.IsEnabled = answers.Count == questions.Count && answers.All(read => read() is not null);
        static TextBlock Label(string value) => new() { Text = value, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 3, 0, 3) };
        body.Children.Add(Label("Answers go to the model. They do not approve any tool action."));
        foreach (var q in questions.OfType<JsonObject>())
        {
            var title = Label($"{q["header"]} · {q["question"]}");
            title.FontWeight = FontWeights.SemiBold;
            title.Margin = new Thickness(0, 16, 0, 6);
            body.Children.Add(title);
            var multi = (bool?)q["multiSelect"] == true;
            var group = new StackPanel();
            body.Children.Add(group);
            var choices = new List<ToggleButton>();
            ToggleButton Choice(string name)
            {
                ToggleButton button = multi ? new CheckBox() : new RadioButton();
                button.Content = Label(name);
                button.HorizontalContentAlignment = HorizontalAlignment.Stretch;
                button.Checked += (_, _) => Refresh();
                button.Unchecked += (_, _) => Refresh();
                group.Children.Add(button);
                return button;
            }
            foreach (var option in q["options"]!.AsArray().OfType<JsonObject>())
            {
                var button = Choice($"{option["label"]} — {option["description"]}");
                choices.Add(button);
                if (!multi && (string?)option["preview"] is { Length: > 0 } text)
                {
                    var preview = Label(text);
                    preview.FontFamily = new FontFamily("Consolas");
                    preview.Margin = new Thickness(24, 4, 0, 8);
                    preview.Visibility = Visibility.Collapsed;
                    button.Checked += (_, _) => preview.Visibility = Visibility.Visible;
                    button.Unchecked += (_, _) => preview.Visibility = Visibility.Collapsed;
                    group.Children.Add(preview);
                }
            }
            var custom = Choice("Other");
            var other = new TextBox { MaxLength = 1000, IsEnabled = false, Margin = new Thickness(20, 2, 0, 4) };
            custom.Checked += (_, _) => other.IsEnabled = true;
            custom.Unchecked += (_, _) => other.IsEnabled = false;
            other.TextChanged += (_, _) => Refresh();
            group.Children.Add(other);
            group.Children.Add(Label("Notes (optional)"));
            var notes = new TextBox { MaxLength = 1000, TextWrapping = TextWrapping.Wrap };
            group.Children.Add(notes);
            answers.Add(() =>
            {
                var selected = new JsonArray();
                for (int i = 0; i < choices.Count; ++i)
                    if (choices[i].IsChecked == true) selected.Add(i);
                var result = new JsonObject { ["selected"] = selected };
                if (custom.IsChecked == true)
                {
                    if (string.IsNullOrWhiteSpace(other.Text)) return null;
                    result["other"] = other.Text.Trim();
                }
                else if (selected.Count == 0) return null;
                if (!string.IsNullOrWhiteSpace(notes.Text)) result["notes"] = notes.Text.Trim();
                return result;
            });
        }
        JsonArray? response = null;
        submit.Click += (_, _) =>
        {
            var rows = new JsonArray();
            foreach (var read in answers)
            {
                if (read() is not { } row) return;
                rows.Add(row);
            }
            if (rows.Count != questions.Count) return;
            response = rows;
            dialog.DialogResult = true;
        };
        return dialog.ShowDialog() == true ? response : null;
    }
}
