// Local /search views adapted from Twigpine/OpenClaude src/commands/search/search.tsx @ 2fb88b8.
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Automation;

namespace Reframe.Shell;

static class AgentSearch
{
    public static bool IsCommand(string text)
    {
        var line = text.TrimStart();
        return line.StartsWith("/search", StringComparison.Ordinal) && (line.Length == 7 || char.IsWhiteSpace(line[7]));
    }

    public static JsonNode? Show(Window owner, string thread, JsonObject view)
    {
        var choices = view["choices"] as JsonArray;
        var secret = (bool?)view["secret"] == true;
        var title = (string?)view["title"] ?? "Web search";
        var dialog = new Window
        {
            Owner = owner, Title = $"{title} — {thread}", Width = 660, Height = choices?.Count > 3 ? 590 : 310,
            MinWidth = 360, MinHeight = 250, WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };
        var panel = new DockPanel { Margin = new Thickness(18) };
        dialog.Content = panel;
        var footer = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 12, 0, 0) };
        var cancel = new Button { Content = "Cancel", IsCancel = true, Padding = new Thickness(14, 6, 14, 6) };
        var apply = new Button { Content = choices is null ? "Save" : "Select", IsDefault = true, Padding = cancel.Padding, Margin = new Thickness(10, 0, 0, 0) };
        footer.Children.Add(cancel);
        footer.Children.Add(apply);
        DockPanel.SetDock(footer, Dock.Bottom);
        panel.Children.Add(footer);
        var info = new TextBlock { Text = "Local search settings · not sent to the model\n" + (string?)view["prompt"], TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 12) };
        DockPanel.SetDock(info, Dock.Top);
        panel.Children.Add(info);
        Control input;
        Func<JsonNode?> read;
        if (choices is not null)
        {
            var list = new ListBox { HorizontalContentAlignment = HorizontalAlignment.Stretch };
            ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
            foreach (var choice in choices)
                list.Items.Add(new TextBlock { Text = (string?)choice, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(6) });
            apply.IsEnabled = false;
            list.SelectionChanged += (_, _) => apply.IsEnabled = list.SelectedIndex >= 0;
            input = list;
            read = () => list.SelectedIndex < 0 ? null : JsonValue.Create(list.SelectedIndex);
        }
        else if (secret)
        {
            var box = new PasswordBox { MaxLength = 4096, VerticalAlignment = VerticalAlignment.Top, Padding = new Thickness(6) };
            input = box;
            read = () => JsonValue.Create(box.Password);
        }
        else
        {
            var box = new TextBox { MaxLength = 512, VerticalAlignment = VerticalAlignment.Top, Padding = new Thickness(6) };
            input = box;
            read = () => JsonValue.Create(box.Text);
        }
        AutomationProperties.SetName(input, title);
        panel.Children.Add(input);
        dialog.ContentRendered += (_, _) => input.Focus();
        apply.Click += (_, _) => dialog.DialogResult = true;
        try { return dialog.ShowDialog() == true ? read() : null; }
        finally { if (input is PasswordBox password) password.Clear(); }
    }
}
