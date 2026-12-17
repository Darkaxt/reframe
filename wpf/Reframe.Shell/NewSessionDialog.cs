using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Where the dialog starts from (NewSessionPreset): a project's "+" gives its folder, provider and locations.</summary>
sealed record NewSessionPreset(string Cwd, string Provider, IReadOnlyList<FolderLocation>? Locations = null);

/// <summary>
/// NewSessionDialog.tsx: provider (with its note), effort, folder (Browse…, the recent folders as chips), name, first
/// message, worktree and, folded under Advanced, permission mode and additional folders; the model is picked beside the effort. Each provider starts
/// with what was used for it last (defaultsFor); an effort picked here stays across providers. Start (or Ctrl+Enter in
/// the first message) asks <see cref="Create"/>; its error is shown above the buttons. Shown in a
/// <see cref="ModalHost"/> (.modal, 520 px).
/// </summary>
sealed class NewSessionDialog
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);
    static string T(string key) => Strings.T(key);

    public Border Frame { get; }
    public TextBox Folder { get; }
    public ComboBox ProviderBox => providerBox;
    public ComboBox RuntimeBox => runtimeBox;
    public ComboBox AgentCatalogBox => agentCatalogBox;
    public ComboBox AgentEffortBox => agentEffortBox;
    public event Action? CloseRequested;
    /// <summary>Creates the session; the task's result is the error (and the WSL distribution without claude), or none.</summary>
    public Func<NewSessionRequest, Task<(string? Error, string? Distro)>>? Create { get; set; }

    readonly ComboBox providerBox, modelBox, effortBox, permissionBox, profileBox, runtimeBox;
    readonly ComboBox agentCatalogBox, agentEffortBox;
    readonly TextBox agentModelBox;
    readonly FrameworkElement nativeModels, agentModelField, agentCodexFields, advancedField;
    IReadOnlyList<NewSession.CodexModel> codexModels = [];
    bool UseRustAgent => Selected(runtimeBox) == "agent";
    bool UseDirectCodex => UseRustAgent && provider == "chatgpt";
    readonly ModelToggles modelToggles;
    readonly FrameworkElement profileField;
    readonly TextBox nameBox, promptBox, worktreeNameBox, addDirsBox;
    readonly CheckBox worktreeBox;
    readonly FrameworkElement worktreeField, advancedBody;
    readonly TextBlock note, error;
    readonly WrapPanel recentPanel;
    readonly Button start, cancel;
    readonly Preferences preferences;
    readonly IReadOnlyDictionary<string, string> roots;
    readonly IReadOnlyList<string> recent;
    readonly NewSessionPreset? preset;
    string provider;
    bool effortPicked, busy, settingEffort;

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

    static TextBox Input(string placeholder = "")
    {
        var box = new TextBox { Style = S("FormInput"), Tag = placeholder };
        SpellCheck.SetIsEnabled(box, false);
        return box;
    }

    static TextBox Area(string placeholder, int rows)
    {
        var box = Input(placeholder);
        box.AcceptsReturn = true;
        box.TextWrapping = TextWrapping.Wrap;
        box.VerticalContentAlignment = VerticalAlignment.Top;
        // rows × the line (17 px at 13 px), the padding and the border.
        box.Height = rows * 17 + 14;
        box.VerticalScrollBarVisibility = ScrollBarVisibility.Auto;
        return box;
    }

    static ComboBox Select(IEnumerable<(string Value, string Label)> options)
    {
        var box = new ComboBox { Style = S("SettingComboBox"), HorizontalAlignment = HorizontalAlignment.Stretch, Height = 30 };
        foreach (var (value, label) in options) box.Items.Add(new ComboBoxItem { Content = label, Tag = value });
        box.SelectedIndex = 0;
        return box;
    }

    static string Selected(ComboBox box) => (box.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    static void Pick(ComboBox box, string? value)
    {
        var index = box.Items.Cast<ComboBoxItem>().ToList().FindIndex(i => (string)i.Tag == (value ?? ""));
        box.SelectedIndex = Math.Max(0, index);
    }

    public NewSessionDialog(Preferences preferences, IReadOnlyDictionary<string, string> roots, IReadOnlyList<string> recent, NewSessionPreset? preset)
    {
        this.preferences = preferences;
        this.roots = roots;
        this.recent = recent;
        this.preset = preset;
        provider = preset?.Provider ?? "chatgpt";

        var content = new StackPanel();
        void Add(UIElement e, double gap = 12)
        {
            if (content.Children.Count > 0 && e is FrameworkElement fe) fe.Margin = new Thickness(fe.Margin.Left, fe.Margin.Top + gap, fe.Margin.Right, fe.Margin.Bottom);
            content.Children.Add(e);
        }
        Add(new TextBlock { Text = T("dialog.title"), FontSize = 15, FontWeight = FontWeights.Bold, LineHeight = 21, LineStackingStrategy = LineStackingStrategy.BlockLineHeight });

        runtimeBox = Select([("native", "Native CLI"), ("agent", "Reframe Agent")]);
        Add(Field("Runtime", runtimeBox));
        providerBox = Select(StateValues.Providers.Select(p => (p, NewSession.ProviderName(p))));
        Pick(providerBox, provider);
        Add(Field(T("dialog.provider"), providerBox));
        // .provider-note: 13 px, muted, line-height 1.45; its margin (0 0 14px) adds to the gap below it.
        note = Text("");
        note.Foreground = B("mutedBrush");
        note.LineHeight = 13 * 1.45;
        note.LineStackingStrategy = LineStackingStrategy.BlockLineHeight;
        note.Margin = new Thickness(0, 0, 0, 14);
        Add(note);

        profileBox = Select([("", T("inline.profiles.lastUsed"))]);
        profileField = Field(T("inline.profiles.pick"), profileBox);
        Add(profileField);

        // Model and effort side by side: the provider's models by name (a model set elsewhere is listed too).
        modelBox = Select([("", T("dialog.modelPlaceholder"))]);
        effortBox = Select(new[] { ("", T("dialog.effortDefault")) }.Concat(NewSession.EffortLevels.Select(l => (l, l))));
        effortBox.SelectionChanged += (_, _) =>
        {
            if (!settingEffort) effortPicked = true;
        };
        var pair = new Grid();
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(3, GridUnitType.Star) });
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(12) });
        pair.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(2, GridUnitType.Star) });
        // OpenAI: the main models, with Fast, Ultrafast and Daybreak below where the model is offered so.
        modelToggles = new ModelToggles(modelBox);
        var modelStack = new StackPanel();
        modelStack.Children.Add(modelBox);
        modelStack.Children.Add(modelToggles.Panel);
        var modelField = Field(T("dialog.model"), modelStack);
        var effortField = Field(T("dialog.effort"), effortBox);
        Grid.SetColumn(effortField, 2);
        pair.Children.Add(modelField);
        pair.Children.Add(effortField);
        AutomationProperties.SetName(modelBox, T("dialog.model"));
        nativeModels = pair;
        Add(pair);
        agentCatalogBox = Select([("", T("dialog.modelPlaceholder"))]);
        agentEffortBox = Select([("", T("dialog.effortDefault"))]);
        var codexFields = new Grid();
        foreach (var column in pair.ColumnDefinitions)
            codexFields.ColumnDefinitions.Add(new ColumnDefinition { Width = column.Width });
        var codexEffortField = Field(T("dialog.effort"), agentEffortBox);
        Grid.SetColumn(codexEffortField, 2);
        codexFields.Children.Add(Field("Codex model", agentCatalogBox));
        codexFields.Children.Add(codexEffortField);
        agentCodexFields = codexFields;
        agentCodexFields.Visibility = Visibility.Collapsed;
        Add(agentCodexFields);
        agentModelBox = Input("Exact model ID (overrides the Codex picker)");
        agentModelField = Field("API model ID", agentModelBox);
        agentModelField.Visibility = Visibility.Collapsed;
        Add(agentModelField);

        Folder = Input(T("dialog.folderPlaceholder"));
        Folder.Text = preset?.Cwd ?? "";
        Folder.TextChanged += (_, _) =>
        {
            ShowError(null, null);
            start!.IsEnabled = Folder.Text.Trim() != "" && !busy && !MissingKey;
            ShowRecent();
        };
        var browse = new Button { Style = S("ButtonBaseStyle"), Content = Text(T("dialog.browse")), Margin = new Thickness(8, 0, 0, 0) };
        AutomationProperties.SetName(browse, T("dialog.browse"));
        browse.Click += (_, _) => Browse();
        var row = new DockPanel();
        DockPanel.SetDock(browse, Dock.Right);
        row.Children.Add(browse);
        row.Children.Add(Folder);
        Add(Field(T("dialog.folder"), row));
        AutomationProperties.SetName(Folder, T("dialog.folder"));
        // .recent: chips 6 px apart, 4 px closer to the folder than the gap.
        recentPanel = new WrapPanel { Margin = new Thickness(0, -4, 0, 0) };
        AutomationProperties.SetName(recentPanel, T("dialog.recent"));
        Add(recentPanel);

        nameBox = Input(T("dialog.namePlaceholder"));
        Add(Field(T("dialog.name"), nameBox));

        promptBox = Area(T("dialog.promptPlaceholder"), 3);
        promptBox.MaxLength = NewSession.MaxPrompt;
        promptBox.PreviewKeyDown += async (_, e) =>
        {
            // Ctrl+Enter starts, as the Start button; Enter alone is a new line.
            if (e.Key != Key.Enter || !Keyboard.Modifiers.HasFlag(ModifierKeys.Control)) return;
            e.Handled = true;
            await SubmitAsync();
        };
        Add(Field(T("dialog.prompt"), promptBox));

        worktreeBox = new CheckBox { Style = S("SettingCheckBox"), Content = Text(T("dialog.worktree")), Margin = new Thickness(-4, 0, 0, 0) };
        AutomationProperties.SetName(worktreeBox, T("dialog.worktree"));
        Add(worktreeBox);
        worktreeNameBox = Input();
        worktreeField = Field(T("dialog.worktreeName"), worktreeNameBox);
        worktreeField.Margin = new Thickness(24, 0, 0, 0);
        worktreeField.Visibility = Visibility.Collapsed;
        Add(worktreeField);
        worktreeBox.Checked += (_, _) => worktreeField.Visibility = Visibility.Visible;
        worktreeBox.Unchecked += (_, _) => worktreeField.Visibility = Visibility.Collapsed;

        // details.advanced: the summary (12 px, muted, the disclosure triangle), folded.
        permissionBox = Select(new[] { ("", T("dialog.default")) }.Concat(NewSession.PermissionModes.Select(m => (m, StateValues.PermissionLabel(m)))));
        addDirsBox = Area(T("dialog.addDirsPlaceholder"), 2);
        var body = new StackPanel { Margin = new Thickness(0, 10, 0, 0), Visibility = Visibility.Collapsed };
        body.Children.Add(Field(T("dialog.permissionMode"), permissionBox));
        var dirs = Field(T("dialog.addDirs"), addDirsBox);
        dirs.Margin = new Thickness(0, 10, 0, 0);
        body.Children.Add(dirs);
        advancedBody = body;
        var triangle = new Path { Data = Geometry.Parse("M0,0 L7,4 L0,8 Z"), Fill = B("mutedBrush"), Width = 7, Height = 8, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(2, 0, 6, 0) };
        var summaryContent = new StackPanel { Orientation = Orientation.Horizontal };
        summaryContent.Children.Add(triangle);
        var summaryText = Text(T("dialog.advanced"), "Text12");
        summaryText.Foreground = B("mutedBrush");
        summaryContent.Children.Add(summaryText);
        var summary = new ToggleButton { Content = summaryContent, Cursor = Cursors.Hand, HorizontalAlignment = HorizontalAlignment.Left, FocusVisualStyle = null };
        summary.Template = new ControlTemplate(typeof(ToggleButton)) { VisualTree = new FrameworkElementFactory(typeof(ContentPresenter)) };
        AutomationProperties.SetName(summary, T("dialog.advanced"));
        summary.Checked += (_, _) => { body.Visibility = Visibility.Visible; triangle.LayoutTransform = new RotateTransform(90); };
        summary.Unchecked += (_, _) => { body.Visibility = Visibility.Collapsed; triangle.LayoutTransform = null; };
        var advanced = new StackPanel();
        advanced.Children.Add(summary);
        advanced.Children.Add(body);
        advancedField = advanced;
        Add(advanced);

        error = Text("");
        error.Foreground = B("dangerBrush");
        error.Visibility = Visibility.Collapsed;
        AutomationProperties.SetLiveSetting(error, AutomationLiveSetting.Assertive);
        Add(error);

        cancel = new Button { Style = S("ButtonBaseStyle"), Content = Text(T("dialog.cancel")), IsCancel = true };
        AutomationProperties.SetName(cancel, T("dialog.cancel"));
        cancel.Click += (_, _) => CloseRequested?.Invoke();
        start = new Button { Style = S("PrimaryButton"), Content = Text(T("dialog.start")), IsDefault = true, Margin = new Thickness(8, 0, 0, 0) };
        AutomationProperties.SetName(start, T("dialog.start"));
        start.Click += async (_, _) => await SubmitAsync();
        start.IsEnabled = Folder.Text.Trim() != "";
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        buttons.Children.Add(cancel);
        buttons.Children.Add(start);
        Add(buttons);

        providerBox.SelectionChanged += (_, _) => PickProvider(Selected(providerBox));
        runtimeBox.SelectionChanged += (_, _) => ShowRuntime();
        agentCatalogBox.SelectionChanged += (_, _) => { ShowCodexEfforts(); ShowError(null, null); };
        agentModelBox.TextChanged += (_, _) =>
        {
            // Enabling/disabling the override drops any earlier explicit effort choice.
            if (UseDirectCodex) ShowCodexEfforts();
            ShowError(null, null);
        };
        ApplyDefaults();
        ShowProfiles();
        ShowNote();
        ShowRecent();

        var (frame, _) = ModalHost.Frame(520, content);
        AutomationProperties.SetName(frame, T("dialog.title"));
        Frame = frame;
    }

    public void SetAgentCatalog(JsonArray models)
    {
        var selected = Selected(agentCatalogBox);
        codexModels = NewSession.ReadCodexModels(models);
        agentCatalogBox.Items.Clear();
        agentCatalogBox.Items.Add(new ComboBoxItem { Content = T("dialog.modelPlaceholder"), Tag = "" });
        foreach (var model in codexModels)
            agentCatalogBox.Items.Add(new ComboBoxItem
            {
                Content = model.Label == model.Id ? model.Id : $"{model.Label} ({model.Id})",
                Tag = model.Id,
                ToolTip = model.Context is { } size ? $"{size:N0} token context" : null,
            });
        Pick(agentCatalogBox, selected);
        agentCatalogBox.IsEnabled = codexModels.Count > 0;
    }

    void ShowCodexEfforts()
    {
        var model = codexModels.FirstOrDefault(m => m.Id == Selected(agentCatalogBox));
        var efforts = string.IsNullOrWhiteSpace(agentModelBox.Text) ? model?.Efforts : null;
        agentEffortBox.Items.Clear();
        agentEffortBox.Items.Add(new ComboBoxItem { Content = T("dialog.effortDefault"), Tag = "" });
        if (efforts is not null)
            foreach (var effort in efforts) agentEffortBox.Items.Add(new ComboBoxItem { Content = effort, Tag = effort });
        agentEffortBox.SelectedIndex = 0;
        agentEffortBox.IsEnabled = efforts is { Count: > 0 };
    }

    void ShowRuntime()
    {
        var native = UseRustAgent ? Visibility.Collapsed : Visibility.Visible;
        nativeModels.Visibility = advancedField.Visibility = worktreeBox.Visibility = native;
        agentModelField.Visibility = UseRustAgent ? Visibility.Visible : Visibility.Collapsed;
        agentCodexFields.Visibility = UseDirectCodex ? Visibility.Visible : Visibility.Collapsed;
        nameBox.Tag = UseRustAgent ? "Optional thread name" : T("dialog.namePlaceholder");
        agentModelBox.Tag = UseDirectCodex ? "Exact model ID (overrides the Codex picker)" : "Provider API model ID (required)";
        worktreeField.Visibility = !UseRustAgent && worktreeBox.IsChecked == true ? Visibility.Visible : Visibility.Collapsed;
        profileField.Visibility = !UseRustAgent && profileBox.Items.Count > 1 ? Visibility.Visible : Visibility.Collapsed;
        ShowNote();
        ShowError(null, null);
    }

    string? RequiredKey => !UseRustAgent ? null : provider switch
    {
        "gemini" => "GEMINI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        _ => null,
    };

    bool MissingKey => RequiredKey is { } key && string.IsNullOrWhiteSpace(Environment.GetEnvironmentVariable(key));

    void ShowNote()
    {
        note.Text = UseRustAgent ? provider switch
        {
            "gemini" => "Direct Gemini API · separate billing via GEMINI_API_KEY. For Antigravity (agy) login use Native CLI.",
            "anthropic" => "Direct Claude API · separate billing via ANTHROPIC_API_KEY. For subscription use Native CLI.",
            _ => "Direct Codex · sign in with reframe-agent --login-openai. Pick a catalog model or enter an exact base model ID, not a proxy variant.",
        } : T(provider switch { "anthropic" => "dialog.providerNote.anthropic", "gemini" => "dialog.providerNote.gemini", _ => "dialog.providerNote.chatgpt" });
        if (MissingKey) note.Text += $" {RequiredKey} is not set.";
        start.IsEnabled = !busy && !MissingKey && Folder.Text.Trim() != "";
    }

    /// <summary>The provider's defaults (an effort picked here stays).</summary>
    void ApplyDefaults()
    {
        var remembered = NewSession.DefaultsFor(preferences, provider);
        ShowModels(remembered.Model);
        if (!effortPicked)
        {
            settingEffort = true;
            Pick(effortBox, remembered.Effort);
            settingEffort = false;
        }
        Pick(permissionBox, remembered.PermissionMode);
        addDirsBox.Text = string.Join("\n", remembered.AddDirs);
    }

    /// <summary>The provider's models in the model select, <paramref name="model"/> picked (listed by its name when it is not
    /// one of them; a Gemini model by its family, the effort picking agy's variant).</summary>
    void ShowModels(string? model)
    {
        modelToggles.Fill(provider, model);
    }

    /// <summary>The provider's profiles in the select (hidden when it has none); "Default settings" is what ApplyDefaults gives.</summary>
    void ShowProfiles()
    {
        var profiles = NewSession.ProfilesFor(preferences, provider);
        profileBox.SelectionChanged -= OnProfileChanged;
        profileBox.Items.Clear();
        profileBox.Items.Add(new ComboBoxItem { Content = T("inline.profiles.lastUsed"), Tag = "" });
        foreach (var profile in profiles) profileBox.Items.Add(new ComboBoxItem { Content = profile.Name, Tag = profile.Id });
        profileBox.SelectedIndex = 0;
        profileBox.SelectionChanged += OnProfileChanged;
        profileField.Visibility = !UseRustAgent && profiles.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void OnProfileChanged(object sender, SelectionChangedEventArgs e) => ApplyProfile();

    /// <summary>A picked profile fills model, effort, permission mode and folders; "Default settings" restores the defaults.</summary>
    void ApplyProfile()
    {
        if (NewSession.ProfilesFor(preferences, provider).FirstOrDefault(x => x.Id == Selected(profileBox)) is not { } profile)
        {
            ApplyDefaults();
            return;
        }
        ShowModels(profile.Model);
        settingEffort = true;
        Pick(effortBox, profile.Effort);
        settingEffort = false;
        Pick(permissionBox, profile.PermissionMode);
        addDirsBox.Text = string.Join("\n", profile.AddDirs ?? []);
    }

    void PickProvider(string next)
    {
        if (next == provider || next == "") return;
        var previous = provider;
        provider = next;
        // Switching providers never opts a new provider into a separately billed API.
        Pick(runtimeBox, "native");
        agentModelBox.Clear();
        Pick(agentCatalogBox, "");
        // The provider's own location of this workspace; else the folder moved from one workspace root to the other.
        var location = preset?.Locations?.FirstOrDefault(l => l.Provider == next)?.Cwd;
        Folder.Text = location is { Length: > 0 } ? location
            : Workspaces.RebaseFolder(Folder.Text, roots.GetValueOrDefault(previous) ?? "", roots.GetValueOrDefault(next) ?? "");
        ApplyDefaults();
        ShowProfiles();
        ShowNote();
        ShowRecent();
    }

    /// <summary>The recent folders outside the other provider's workspace root, as chips (the current one selected).</summary>
    void ShowRecent()
    {
        recentPanel.Children.Clear();
        foreach (var folder in NewSession.ProviderRecent(recent, roots, provider))
        {
            var selected = folder == Folder.Text;
            var chip = new Button
            {
                Content = new TextBlock { Text = NewSession.FolderName(folder) is { Length: > 0 } n ? n : folder, Style = S("Text12"), Foreground = B(selected ? "textBrush" : "mutedBrush") },
                ToolTip = folder, Cursor = Cursors.Hand, Margin = new Thickness(0, 0, 6, 6), FocusVisualStyle = null,
            };
            var border = new FrameworkElementFactory(typeof(Border));
            border.SetValue(Border.PaddingProperty, new Thickness(10, 2, 10, 2));
            border.SetValue(Border.BorderThicknessProperty, new Thickness(1));
            border.SetValue(Border.CornerRadiusProperty, new CornerRadius(999));
            border.SetValue(Border.BackgroundProperty, B("bgBrush"));
            border.SetValue(Border.BorderBrushProperty, B(selected ? "accentBrush" : "borderBrush"));
            border.AppendChild(new FrameworkElementFactory(typeof(ContentPresenter)));
            chip.Template = new ControlTemplate(typeof(Button)) { VisualTree = border };
            AutomationProperties.SetName(chip, folder);
            chip.Click += (_, _) => Folder.Text = folder;
            recentPanel.Children.Add(chip);
        }
        recentPanel.Visibility = recentPanel.Children.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void Browse()
    {
        var dialog = new Microsoft.Win32.OpenFolderDialog();
        if (System.IO.Directory.Exists(Folder.Text.Trim())) dialog.InitialDirectory = Folder.Text.Trim();
        if (dialog.ShowDialog(Window.GetWindow(Frame)) == true) Folder.Text = dialog.FolderName;
    }

    /// <summary>The request as createSession takes it (the fields trimmed there). The choices left at the provider's
    /// defaults (with no other profile picked) follow them.</summary>
    public NewSessionRequest Request()
    {
        if (UseRustAgent)
        {
            var exact = agentModelBox.Text.Trim();
            var usesCatalog = UseDirectCodex && exact == "";
            return new(Folder.Text.Trim(), provider, nameBox.Text.Trim(), Model: usesCatalog ? Selected(agentCatalogBox) : exact,
                Effort: usesCatalog && Selected(agentEffortBox) is { Length: > 0 } selectedEffort ? selectedEffort : null,
                InitialPrompt: promptBox.Text.Trim(), UseRustAgent: true);
        }

        var model = modelToggles.Value is { Length: > 0 } m ? m : null;
        // null: nothing chosen yet (Settings' default); "": the CLI's own.
        var effort = Selected(effortBox);
        var mode = Selected(permissionBox) is { Length: > 0 } p ? p : null;
        var follows = Selected(profileBox) == "" ? NewSession.Following(NewSession.DefaultsFor(preferences, provider), model, effort, mode) : null;
        return new(Folder.Text.Trim(), provider, nameBox.Text.Trim() is { Length: > 0 } name ? name : null, worktreeBox.IsChecked == true,
            worktreeBox.IsChecked == true && worktreeNameBox.Text.Trim() is { Length: > 0 } w ? w : null,
            model, effort, mode, NewSession.ParseAddDirs(addDirsBox.Text), promptBox.Text.Trim() is { Length: > 0 } prompt ? prompt : null,
            Follows: follows);
    }

    public async Task SubmitAsync()
    {
        if (busy || MissingKey || Create is null || Folder.Text.Trim() == "") return;
        var request = Request();
        if (NewSession.RustAgentRequestError(request, Environment.GetEnvironmentVariable("REFRAME_WSL_SHARE")) is { } validationError)
        {
            ShowError(validationError, null);
            return;
        }
        busy = true;
        start.IsEnabled = false;
        (string? Error, string? Distro) result;
        try
        {
            result = await Create(request);
        }
        finally
        {
            busy = false;
            ShowNote();
        }
        if (result.Error is null) CloseRequested?.Invoke();
        else ShowError(result.Error, result.Distro);
    }

    /// <summary>.form-error: the WSL distribution without claude, else dialog.error.*.</summary>
    void ShowError(string? code, string? distro)
    {
        if (code is null)
        {
            error.Visibility = Visibility.Collapsed;
            return;
        }
        var text = code switch
        {
            "agentStartFailed" => "Reframe Agent could not open this session. Check the API model ID and host status.",
            "agentWindowsOnly" => "Reframe Agent requires a Windows folder, not a WSL folder.",
            "agentModelRequired" => "Enter a provider API model ID, not a native CLI alias.",
            _ => distro is not null ? Strings.T("error.claudeNotFoundInWsl", ("distro", distro)) : T($"dialog.error.{code}"),
        };
        if (code == "claudeNotFound" && distro is null) text += " " + T("error.claudeOnlyInWsl");
        error.Text = text;
        error.Visibility = Visibility.Visible;
    }
}
