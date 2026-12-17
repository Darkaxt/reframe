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
/// <see cref="ModalHost"/> (.modal, 520 px). Provider and model are picked as in the New Session dialog: the provider's
/// own models by name (<see cref="ModelNames.Options"/>), with Fast, Ultrafast and Daybreak for OpenAI models.
/// </summary>
sealed class ChatModelDialog
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    public Border Frame { get; }
    /// <summary>The model select (focused when the dialog opens).</summary>
    public Control Model => modelBox;
    public event Action? CloseRequested;
    /// <summary>Applies provider and model; the task's result is the error to show, or null (then the dialog closes).</summary>
    public Func<string, string, Task<string?>>? Apply { get; set; }

    readonly ComboBox provider, modelBox;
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

    public ChatModelDialog(int count, string initialProvider, string? initialModel)
    {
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

        // The provider's models as the New Session dialog lists them, the toggles below for OpenAI models.
        modelBox = new ComboBox { Style = S("SettingComboBox"), HorizontalAlignment = HorizontalAlignment.Stretch, Height = 30 };
        modelToggles = new ModelToggles(modelBox);
        var modelStack = new StackPanel();
        modelStack.Children.Add(modelBox);
        modelStack.Children.Add(modelToggles.Panel);
        Add(Field("Model", modelStack));
        AutomationProperties.SetName(modelBox, "Model");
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
            if (e.Key == Key.Enter && !busy && Keyboard.FocusedElement is not (ComboBox or ComboBoxItem))
            {
                e.Handled = true;
                await SubmitAsync();
            }
        };
        AutomationProperties.SetName(frame, "Change selected chats’ model");
        Frame = frame;
    }

    string Provider => (provider.SelectedItem as ComboBoxItem)?.Tag as string ?? "chatgpt";

    /// <summary>The provider's models in the select, <paramref name="model"/> picked (listed by its name when it is not one
    /// of them), as NewSessionDialog.ShowModels.</summary>
    void ShowModels(string? model)
    {
        modelBox.Items.Clear();
        var (options, selected) = ModelNames.Options(Provider, model);
        foreach (var (id, label, _) in options)
            modelBox.Items.Add(new ComboBoxItem { Content = id == "" ? T("dialog.modelPlaceholder") : label, Tag = id });
        var index = modelBox.Items.Cast<ComboBoxItem>().ToList().FindIndex(i => (string)i.Tag == selected);
        modelBox.SelectedIndex = Math.Max(0, index);
        modelToggles.Show(Provider, model);
    }

    void ShowNote() => note.Text =
        $"Applies {ProviderName(Provider)} and this model to the selected eligible chats, including chats currently using another provider. Provider default uses that provider’s default. Existing conversations are preserved.";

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
        foreach (var control in new Control[] { provider, modelBox, cancel, submit }) control.IsEnabled = false;
        modelToggles.Panel.IsEnabled = false;
        ((TextBlock)submit.Content).Text = "Applying…";
        string? failure;
        try
        {
            failure = await Apply(Provider, model);
        }
        finally
        {
            busy = false;
            foreach (var control in new Control[] { provider, modelBox, cancel, submit }) control.IsEnabled = true;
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
