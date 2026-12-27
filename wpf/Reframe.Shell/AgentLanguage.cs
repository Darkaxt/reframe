// Local /lsp setup and recommendation dialogs adapted from Twigpine/OpenClaude
// src/components/LspRecommendation/LspRecommendationMenu.tsx and src/utils/plugins/pluginOptionsStorage.ts @ 2fb88b8.
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Threading;

namespace Reframe.Shell;

static class AgentLanguage
{
    static readonly object OfferTag = new();

    /// <summary>One field of the options dialog. Required means that Save needs a non-empty answer.</summary>
    sealed record OptionInput(string Key, string Label, bool Required, Control Control, Func<string> Read);

    public static bool IsCommand(string text)
    {
        var line = text.TrimStart();
        return Match(line, "/lsp") || Match(line, "/diagnostics") || Match(line, "/reload-plugins");
    }

    static bool Match(string line, string command) =>
        line.StartsWith(command, StringComparison.Ordinal)
        && (line.Length == command.Length || char.IsWhiteSpace(line[command.Length]));

    public static JsonNode? Show(Window owner, string thread, JsonObject view) =>
        (string?)view["kind"] == "options" ? ShowOptions(owner, thread, view) : null;

    public static Action ShowRecommendation(Window owner, string thread, JsonObject view, Action<JsonNode?> respond)
    {
        var title = (string?)view["title"] ?? "LSP Plugin Recommendation";
        var plugin = (string?)view["plugin"] ?? "";
        var extension = (string?)view["extension"] ?? "";
        var description = (string?)view["description"] ?? "";
        var prompt = (string?)view["prompt"] ?? "Enable go-to-definition and error checking for these files?";
        var timeoutSeconds = Math.Max(1, (int?)view["timeout"] ?? 30);
        var choices = (view["choices"] as JsonArray)?.Select(c => (string?)c ?? "").Where(s => s.Length > 0).ToArray();
        if (choices is null || choices.Length == 0)
            choices = ["Yes, install", "No, not now", "Never for this plugin", "Disable all suggestions"];

        var dialog = new Window
        {
            Owner = owner,
            Title = $"{title} — {thread}",
            Tag = OfferTag,
            Width = 560,
            Height = 360,
            MinWidth = 380,
            MinHeight = 280,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };

        var panel = new DockPanel { Margin = new Thickness(18) };
        dialog.Content = panel;

        var footer = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Right,
            Margin = new Thickness(0, 12, 0, 0),
        };
        var cancel = new Button { Content = "No (Esc)", IsCancel = true, Padding = new Thickness(14, 6, 14, 6) };
        var select = new Button { Content = "Select", IsDefault = true, Padding = cancel.Padding, Margin = new Thickness(10, 0, 0, 0) };
        footer.Children.Add(cancel);
        footer.Children.Add(select);
        DockPanel.SetDock(footer, Dock.Bottom);
        panel.Children.Add(footer);

        var headerLines = new List<string> { "Local language server recommendation · not sent to the model" };
        if (plugin.Length > 0 || extension.Length > 0)
            headerLines.Add(extension.Length > 0 ? $"{plugin} ({extension})" : plugin);
        if (description.Length > 0)
            headerLines.Add(description);
        headerLines.Add(prompt);

        var info = new TextBlock
        {
            Text = string.Join("\n", headerLines),
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 0, 0, 12),
        };
        var header = new ScrollViewer { Content = info, MaxHeight = 100, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        DockPanel.SetDock(header, Dock.Top);
        panel.Children.Add(header);

        var list = new ListBox { HorizontalContentAlignment = HorizontalAlignment.Stretch };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        foreach (var choice in choices)
            list.Items.Add(new TextBlock { Text = choice, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(6) });
        list.SelectedIndex = 1;
        AutomationProperties.SetName(list, title);
        panel.Children.Add(list);

        var selection = 1;
        var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(timeoutSeconds) };
        timer.Tick += (_, _) => dialog.Close();
        dialog.Closed += (_, _) =>
        {
            timer.Stop();
            respond(JsonValue.Create(selection));
        };
        void Choose()
        {
            if (list.SelectedIndex < 0) return;
            selection = list.SelectedIndex;
            dialog.Close();
        }
        cancel.IsCancel = false;
        cancel.Click += (_, _) => dialog.Close();
        dialog.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != System.Windows.Input.Key.Escape) return;
            e.Handled = true;
            dialog.Close();
        };
        select.Click += (_, _) => Choose();
        list.MouseDoubleClick += (_, _) => Choose();
        dialog.ShowActivated = false;
        dialog.Show();
        timer.Start();
        return () => { if (dialog.IsVisible) dialog.Close(); };
    }

    static JsonNode? ShowOptions(Window owner, string thread, JsonObject view)
    {
        var plugin = (string?)view["plugin"] ?? "plugin";
        var fields = view["fields"] as JsonArray;
        if (fields is null || fields.Count == 0)
            return new JsonObject();

        var title = $"Configure {plugin}";
        var dialog = new Window
        {
            Owner = owner,
            Title = $"{title} — {thread}",
            Width = 600,
            Height = Math.Min(640, 220 + fields.Count * 88),
            MinWidth = 400,
            MinHeight = 260,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };

        var panel = new DockPanel { Margin = new Thickness(18) };
        dialog.Content = panel;

        var footer = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Right,
            Margin = new Thickness(0, 12, 0, 0),
        };
        var cancel = new Button { Content = "Cancel", IsCancel = true, Padding = new Thickness(14, 6, 14, 6) };
        var save = new Button { Content = "Save", IsDefault = true, Padding = cancel.Padding, Margin = new Thickness(10, 0, 0, 0) };
        footer.Children.Add(cancel);
        footer.Children.Add(save);
        DockPanel.SetDock(footer, Dock.Bottom);
        panel.Children.Add(footer);

        var info = new TextBlock
        {
            Text = $"Local plugin options for {plugin} · not sent to the model",
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 0, 0, 12),
        };
        DockPanel.SetDock(info, Dock.Top);
        panel.Children.Add(info);

        var notice = new TextBlock
        {
            FontWeight = FontWeights.SemiBold,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 12, 0, 0),
            Visibility = Visibility.Collapsed,
        };
        AutomationProperties.SetLiveSetting(notice, AutomationLiveSetting.Assertive);
        DockPanel.SetDock(notice, Dock.Bottom);
        panel.Children.Add(notice);

        var form = new StackPanel();
        var scroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Content = form,
        };
        panel.Children.Add(scroll);

        var inputs = new List<OptionInput>();
        var passwords = new List<PasswordBox>();
        foreach (var field in fields.OfType<JsonObject>())
            if (AddOption(form, field, passwords) is { } input)
                inputs.Add(input);

        dialog.ContentRendered += (_, _) => inputs.FirstOrDefault()?.Control.Focus();
        save.Click += (_, _) =>
        {
            if (inputs.Find(i => i.Required && i.Read().Length == 0) is { } unanswered)
            {
                notice.Text = $"{unanswered.Label} needs a value.";
                notice.Visibility = Visibility.Visible;
                unanswered.Control.BringIntoView();
                unanswered.Control.Focus();
                return;
            }
            dialog.DialogResult = true;
        };

        try
        {
            if (dialog.ShowDialog() != true)
                return null;
            var result = new JsonObject();
            foreach (var input in inputs)
                result[input.Key] = JsonValue.Create(input.Read());
            return result;
        }
        finally
        {
            foreach (var password in passwords)
                password.Clear();
        }
    }

    static OptionInput? AddOption(Panel form, JsonObject field, List<PasswordBox> passwords)
    {
        var key = (string?)field["key"];
        if (string.IsNullOrEmpty(key)) return null;

        var label = (string?)field["title"];
        if (string.IsNullOrEmpty(label)) label = key;
        var description = (string?)field["description"] ?? "";
        var range = (string?)field["range"] ?? "";
        var required = (bool?)field["required"] == true;
        var sensitive = (bool?)field["sensitive"] == true;
        var keepsSaved = sensitive && (bool?)field["hasValue"] == true;

        var group = new StackPanel { Margin = new Thickness(0, 0, 0, 12) };
        group.Children.Add(new TextBlock
        {
            Text = required ? $"{label} *" : label,
            FontWeight = FontWeights.SemiBold,
            TextWrapping = TextWrapping.Wrap,
        });

        var hints = new List<string>();
        if (description.Length > 0) hints.Add(description);
        if (range.Length > 0) hints.Add(range);
        if (keepsSaved) hints.Add("Value saved — leave blank to keep current value.");
        else if ((bool?)field["multiple"] == true) hints.Add("JSON array of strings, e.g. [\"a\", \"b\"].");
        if (hints.Count > 0)
        {
            group.Children.Add(new TextBlock
            {
                Text = string.Join(" ", hints),
                TextWrapping = TextWrapping.Wrap,
                Opacity = 0.75,
                Margin = new Thickness(0, 2, 0, 4),
            });
        }

        var (control, read) = OptionControl(field, label, required, sensitive);
        if (control is PasswordBox password) passwords.Add(password);
        AutomationProperties.SetName(control, label);
        if (hints.Count > 0) AutomationProperties.SetHelpText(control, string.Join(" ", hints));
        group.Children.Add(control);
        form.Children.Add(group);
        return new OptionInput(key, label, required && !keepsSaved, control, read);
    }

    /// <summary>The input for a field and its answer as text. An unanswered field stays visibly unset and reads as "".</summary>
    static (Control Control, Func<string> Read) OptionControl(JsonObject field, string label, bool required, bool sensitive)
    {
        if (sensitive)
        {
            var secret = new PasswordBox { MaxLength = 4096, Padding = new Thickness(6) };
            return (secret, () => secret.Password);
        }

        var value = (string?)field["value"] ?? "";
        var options = (field["options"] as JsonArray)?.Select(o => (string?)o ?? "").Where(s => s.Length > 0).ToArray();
        if (options is { Length: > 0 })
        {
            var combo = new ComboBox { IsEditable = false, Padding = new Thickness(6) };
            foreach (var option in options)
                combo.Items.Add(option);
            if (options.Contains(value))
                combo.SelectedItem = value;
            return (combo, () => combo.SelectedItem as string ?? "");
        }

        if ((string?)field["type"] == "boolean")
        {
            // Without a value the box starts indeterminate. A click on a required one picks true or false.
            var check = new CheckBox
            {
                Content = label,
                IsThreeState = !required,
                IsChecked = bool.TryParse(value, out var set) ? set : null,
            };
            return (check, () => check.IsChecked switch { true => "true", false => "false", null => "" });
        }

        var box = new TextBox { Text = value, MaxLength = 4096, Padding = new Thickness(6) };
        return (box, () => box.Text);
    }
}
