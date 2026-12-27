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

    public static void ShowRecommendation(Window owner, string thread, JsonObject view, Action<JsonNode?> respond)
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

        var form = new StackPanel();
        var scroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Content = form,
        };
        panel.Children.Add(scroll);

        var readers = new List<(string Key, Func<JsonNode?> Read)>();
        var passwords = new List<PasswordBox>();
        Control? firstInput = null;

        foreach (var field in fields.OfType<JsonObject>())
        {
            var key = (string?)field["key"];
            if (string.IsNullOrEmpty(key)) continue;

            var type = (string?)field["type"] ?? "string";
            var label = (string?)field["title"];
            if (string.IsNullOrEmpty(label)) label = key;
            var description = (string?)field["description"] ?? "";
            var required = (bool?)field["required"] == true;
            var multiple = (bool?)field["multiple"] == true;
            var sensitive = (bool?)field["sensitive"] == true;
            var hasValue = (bool?)field["hasValue"] == true;
            var value = sensitive ? "" : (string?)field["value"] ?? "";
            var options = (field["options"] as JsonArray)?.Select(o => (string?)o).Where(s => !string.IsNullOrEmpty(s)).Cast<string>().ToArray();

            var group = new StackPanel { Margin = new Thickness(0, 0, 0, 12) };
            group.Children.Add(new TextBlock
            {
                Text = required ? $"{label} *" : label,
                FontWeight = FontWeights.SemiBold,
                TextWrapping = TextWrapping.Wrap,
            });

            var hints = new List<string>();
            if (description.Length > 0) hints.Add(description);
            if (sensitive && hasValue) hints.Add("Value saved — leave blank to keep current value.");
            else if (multiple) hints.Add("JSON array of strings, e.g. [\"a\", \"b\"].");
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

            Control input;
            Func<JsonNode?> read;
            if (sensitive)
            {
                var box = new PasswordBox { MaxLength = 4096, Padding = new Thickness(6) };
                passwords.Add(box);
                input = box;
                read = () => JsonValue.Create(box.Password);
            }
            else if (options is { Length: > 0 })
            {
                var combo = new ComboBox { IsEditable = false, Padding = new Thickness(6) };
                foreach (var opt in options)
                    combo.Items.Add(opt);
                if (value.Length > 0 && options.Contains(value))
                    combo.SelectedItem = value;
                else if (required)
                    combo.SelectedIndex = 0;
                input = combo;
                read = () => JsonValue.Create(combo.SelectedItem as string ?? "");
            }
            else if (type == "boolean")
            {
                var check = new CheckBox
                {
                    Content = label,
                    IsThreeState = !required,
                    IsChecked = value.Equals("true", StringComparison.OrdinalIgnoreCase) ? true
                        : value.Equals("false", StringComparison.OrdinalIgnoreCase) ? false
                        : required ? false : null,
                };
                input = check;
                read = () => check.IsChecked switch
                {
                    true => JsonValue.Create("true"),
                    false => JsonValue.Create("false"),
                    null => JsonValue.Create(""),
                };
            }
            else
            {
                var box = new TextBox { Text = value, MaxLength = 4096, Padding = new Thickness(6) };
                input = box;
                read = () => JsonValue.Create(box.Text);
            }

            AutomationProperties.SetName(input, label);
            group.Children.Add(input);
            form.Children.Add(group);
            readers.Add((key, read));
            firstInput ??= input;
        }

        dialog.ContentRendered += (_, _) => firstInput?.Focus();
        save.Click += (_, _) => dialog.DialogResult = true;

        try
        {
            if (dialog.ShowDialog() != true)
                return null;
            var result = new JsonObject();
            foreach (var (key, read) in readers)
                result[key] = read();
            return result;
        }
        finally
        {
            foreach (var password in passwords)
                password.Clear();
        }
    }
}
