using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;
using static Reframe.Shell.Core.Strings;

namespace Reframe.Shell;

/// <summary>
/// ChatModelDialog.tsx: the selected chats' provider and model (empty: the provider's default), applied to the
/// eligible ones by <see cref="Apply"/> (changeChatModels); its error is shown under the note. Shown in a
/// <see cref="ModalHost"/> (.modal, 520 px). Provider, model and effort are picked as in the New Session dialog: the
/// provider's own models by name (<see cref="ModelNames.Options"/>), Fast, Ultrafast and Daybreak below for OpenAI
/// models, and the effort beside them.</summary>
/// </summary>
sealed class ChatModelDialog
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    public Border Frame { get; }
    /// <summary>The model select (focused when the dialog opens).</summary>
    public Control Model => modelBox;
    public event Action? CloseRequested;
    /// <summary>Applies provider, model and effort ("" for the defaults); the task's result is the error to show, or null
    /// (then the dialog closes).</summary>
    public Func<string, string, string, Task<string?>>? Apply { get; set; }

    readonly ComboBox provider, modelBox, effortBox;
    readonly ModelToggles modelToggles;
    readonly TextBlock note, error;
    readonly Button cancel, submit;
    bool busy;

    static string ProviderName(string p) => NewSession.ProviderName(p);

    static TextBlock Text(string text, string style = "Text13") => new() { Text = text, Style = S(style), TextWrapping = TextWrapping.Wrap };

    /// <summary>.field: its label (12 px, muted) 4 px above the control.</summary>
    static StackPanel Field(string label, FrameworkElement control)
    {
        var field = new StackPanel();
        var caption = Text(label, "Text12");
        caption.Foreground = B("mutedBrush");
        caption.Margin = new Thickness(0, 0, 0, 4);
        field.Children.Add(caption);
        field.Children.Add(control);
        AutomationProperties.SetName(control, label);
        return field;
    }

    public ChatModelDialog(int count, string initialProvider, string? initialModel, string? initialEffort)
    {
        // A Gemini model kept with agy's effort suffix (the model sync) shows as its family and that effort.
        if (initialProvider == "gemini" && initialModel?.Trim() is { Length: > 0 } full
            && ModelNames.GeminiFamily(full) is var family && !string.Equals(family, full, StringComparison.OrdinalIgnoreCase))
        {
            initialEffort = full[(family.Length + 1)..].ToLowerInvariant();
            initialModel = family;
        }
        var content = new StackPanel();
        void Add(UIElement e, double gap = 12)
        {
            if (content.Children.Count > 0 && e is FrameworkElement fe) fe.Margin = new Thickness(fe.Margin.Left, fe.Margin.Top + gap, fe.Margin.Right, fe.Margin.Bottom);
            content.Children.Add(e);
        }
        var title = new TextBlock
        {
            Text = "Change selected chats’ model", FontSize = 15, FontWeight = FontWeights.Bold, LineHeight = 21,
            LineStackingStrategy = LineStackingStrategy.BlockLineHeight,
        };
        Add(title);
        // h2 and p keep their default margins (the paragraph sits 45 px under the title, the first field 42 px under it).
        Add(Text($"{count} selected chats. Only inactive native chats can change."), 25);

        provider = new ComboBox { Style = S("SettingComboBox"), HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (var p in StateValues.Providers) provider.Items.Add(new ComboBoxItem { Content = ProviderName(p), Tag = p });
        provider.SelectedIndex = Math.Max(0, StateValues.Providers.ToList().IndexOf(initialProvider));
        provider.MinHeight = 30;
        Add(Field("Model provider", provider), 24);

        // Model and effort side by side, as the New Session dialog: the provider's models by name, the toggles below for
        // OpenAI models.
        modelBox = new ComboBox { Style = S("SettingComboBox"), HorizontalAlignment = HorizontalAlignment.Stretch, Height = 30 };
        effortBox = new ComboBox { Style = S("SettingComboBox"), HorizontalAlignment = HorizontalAlignment.Stretch, Height = 30 };
        foreach (var (value, label) in new[] { ("", T("dialog.effortDefault")) }.Concat(NewSession.EffortLevels.Select(l => (l, l))))
            effortBox.Items.Add(new ComboBoxItem { Content = label, Tag = value });
        effortBox.SelectedIndex = Math.Max(0, effortBox.Items.Cast<ComboBoxItem>().ToList().FindIndex(i => (string)i.Tag == (initialEffort ?? "")));
        modelToggles = new ModelToggles(modelBox);
        var modelStack = new StackPanel();
        modelStack.Children.Add(modelBox);
        modelStack.Children.Add(modelToggles.Panel);
        var pair = new Grid();
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(3, GridUnitType.Star) });
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(12) });
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(2, GridUnitType.Star) });
        var modelField = Field(T("dialog.model"), modelStack);
        var effortField = Field(T("dialog.effort"), effortBox);
        Grid.SetColumn(effortField, 2);
        pair.Children.Add(modelField);
        pair.Children.Add(effortField);
        Add(pair);
        ShowModels(initialModel);

        // .provider-note: 13 px, muted, line-height 1.45; its margin (0 0 14px) adds to the gap below it.
        note = Text("");
        note.Foreground = B("mutedBrush");
        note.LineHeight = 13 * 1.45;
        note.LineStackingStrategy = LineStackingStrategy.BlockLineHeight;
        note.Margin = new Thickness(0, 0, 0, 14);
        Add(note);
        provider.SelectionChanged += (_, _) =>
        {
            ShowModels(null);
            ShowNote();
        };
        ShowNote();

        error = Text("");
        error.Foreground = B("dangerBrush");
        error.Visibility = Visibility.Collapsed;
        AutomationProperties.SetLiveSetting(error, AutomationLiveSetting.Assertive);
        Add(error);

        cancel = new Button { Style = S("ButtonBaseStyle"), Content = Text("Cancel"), IsCancel = true };
        cancel.Click += (_, _) => Close();
        submit = new Button { Style = S("PrimaryButton"), Content = Text("Apply to selected chats"), IsDefault = true, Margin = new Thickness(8, 0, 0, 0) };
        AutomationProperties.SetName(submit, "Apply to selected chats");
        submit.Click += async (_, _) => await SubmitAsync();
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        buttons.Children.Add(cancel);
        buttons.Children.Add(submit);
        Add(buttons);

        var (frame, _) = ModalHost.Frame(520, content);
        frame.PreviewKeyDown += async (_, e) =>
        {
            if (e.Key == Key.Enter && !busy && Keyboard.FocusedElement is not (ComboBox or ComboBoxItem or System.Windows.Controls.Primitives.ButtonBase))
            {
                e.Handled = true;
                await SubmitAsync();
            }
        };
        AutomationProperties.SetName(frame, "Change selected chats’ model");
        Frame = frame;
    }

    string Provider => (provider.SelectedItem as ComboBoxItem)?.Tag as string ?? "chatgpt";

    /// <summary>The provider's models in the select as the New Session dialog lists them, <paramref name="model"/> picked.</summary>
    void ShowModels(string? model) => modelToggles.Fill(Provider, model);

    string Effort => (effortBox.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    void ShowNote() => note.Text =
        $"Applies {ProviderName(Provider)}, this model and effort to the selected eligible chats, including chats currently using another provider. Provider default uses that provider’s default. Existing conversations are preserved.";

    void Close()
    {
        if (!busy) CloseRequested?.Invoke();
    }

    async Task SubmitAsync()
    {
        if (busy || Apply is null) return;
        var model = modelToggles.Value.Trim();
        if (!ChatHistory.ValidModel(model))
        {
            ShowError("Invalid selected chats/provider/model.");
            return;
        }
        busy = true;
        ShowError("");
        foreach (var control in new Control[] { provider, modelBox, effortBox, cancel, submit }) control.IsEnabled = false;
        modelToggles.Panel.IsEnabled = false;
        ((TextBlock)submit.Content).Text = "Applying…";
        string? failure;
        try
        {
            failure = await Apply(Provider, model, Effort);
        }
        finally
        {
            busy = false;
            foreach (var control in new Control[] { provider, modelBox, effortBox, cancel, submit }) control.IsEnabled = true;
            modelToggles.Panel.IsEnabled = true;
            ((TextBlock)submit.Content).Text = "Apply to selected chats";
        }
        if (failure is null) CloseRequested?.Invoke();
        else ShowError(failure);
    }

    void ShowError(string text)
    {
        error.Text = text;
        error.Visibility = text == "" ? Visibility.Collapsed : Visibility.Visible;
    }
}
