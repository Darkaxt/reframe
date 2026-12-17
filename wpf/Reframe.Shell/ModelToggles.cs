using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;
using static Reframe.Shell.Core.Strings;

namespace Reframe.Shell;

/// <summary>Fast, Ultrafast and Daybreak beside an OpenAI model select that lists the main models only
/// (<see cref="ModelNames.OpenAiMain"/>): each toggle can be set when the picked model is offered so (the proxy's model
/// list, <see cref="ModelNames.OpenAi"/>), and <see cref="Value"/> is the model's id with them. Hidden for Claude and
/// Gemini, whose selects list ids as they are.</summary>
sealed class ModelToggles
{
    readonly ComboBox box;
    readonly CheckBox fast, ultrafast, daybreak;
    bool openAi, showing;
    /// <summary>The proxy's model list as it was when the select was filled: a refresh while the picker is open does not
    /// change what a checked toggle means.</summary>
    IReadOnlyList<string> ids = ModelNames.OpenAi;
    public readonly WrapPanel Panel = new() { Margin = new Thickness(0, 6, 0, 0) };
    /// <summary>A toggle was set or cleared by the user.</summary>
    public event Action? Changed;

    public ModelToggles(ComboBox box)
    {
        this.box = box;
        CheckBox Toggle(string key)
        {
            var toggle = new CheckBox
            {
                Style = (Style)Application.Current.FindResource("SettingCheckBox"),
                Content = new TextBlock { Text = T(key), Style = (Style)Application.Current.FindResource("Text13") },
                Margin = new Thickness(-4, 0, 12, 0),
            };
            AutomationProperties.SetName(toggle, T(key));
            toggle.Click += (_, _) =>
            {
                // Fast and Ultrafast are one speed: setting one clears the other.
                if (toggle.IsChecked == true && toggle == fast) ultrafast!.IsChecked = false;
                if (toggle.IsChecked == true && toggle == ultrafast) fast!.IsChecked = false;
                Refresh();
                Changed?.Invoke();
            };
            Panel.Children.Add(toggle);
            return toggle;
        }
        fast = Toggle("model.fast");
        ultrafast = Toggle("model.ultrafast");
        daybreak = Toggle("model.daybreak");
        box.SelectionChanged += (_, _) =>
        {
            if (!showing) Refresh();
        };
    }

    string Main => (box.SelectedItem as ComboBoxItem)?.Tag as string ?? "";
    string Speed => fast.IsChecked == true ? "fast" : ultrafast.IsChecked == true ? "ultrafast" : "";
    /// <summary>A main model of the list the select was filled from (<see cref="ids"/>), not of a newer one.</summary>
    bool IsMain(string model) =>
        model.Length > 0 && ids.Any(id => string.Equals(ModelNames.Variant(id).Main, model, StringComparison.OrdinalIgnoreCase));

    /// <summary>The select filled with <paramref name="provider"/>'s models (<see cref="ModelNames.Options"/>, "Default"
    /// first), <paramref name="model"/> picked (listed by its name when it is not one of them), and the toggles for it.
    /// <paramref name="exact"/> lists and picks a Gemini id with its effort (gemini-4-neon-xhigh) as it is instead of its
    /// family, for a dialog that has no effort select.</summary>
    public void Fill(string provider, string? model, bool exact = false)
    {
        box.Items.Clear();
        var (options, selected) = ModelNames.Options(provider, model);
        foreach (var (id, label, _) in options) box.Items.Add(new ComboBoxItem { Content = id == "" ? T("dialog.modelPlaceholder") : label, Tag = id });
        // Only an id that is a family with agy's effort suffix: "default" and other ids are listed as Options lists them.
        if (exact && provider == "gemini" && model?.Trim() is { Length: > 0 } full
            && !string.Equals(ModelNames.GeminiFamily(full), full, StringComparison.OrdinalIgnoreCase))
        {
            box.Items.Add(new ComboBoxItem { Content = ModelNames.Label(full), Tag = full });
            selected = full;
        }
        var index = box.Items.Cast<ComboBoxItem>().ToList().FindIndex(i => (string)i.Tag == selected);
        box.SelectedIndex = Math.Max(0, index);
        Show(provider, model);
    }

    /// <summary>The toggles for <paramref name="model"/> (the full id), once the select shows <paramref name="provider"/>'s models.</summary>
    public void Show(string provider, string? model)
    {
        ids = ModelNames.OpenAi;
        openAi = provider is not ("anthropic" or "gemini");
        showing = true;
        var (_, isDaybreak, speed) = ModelNames.Variant(model ?? "");
        var known = model is { Length: > 0 } && ids.Contains(model, StringComparer.OrdinalIgnoreCase);
        fast.IsChecked = known && speed == "fast";
        ultrafast.IsChecked = known && speed == "ultrafast";
        daybreak.IsChecked = known && isDaybreak;
        showing = false;
        Refresh();
    }

    /// <summary>Which toggles can be set for the picked model: a toggle is enabled when the model is offered with it (and
    /// the other toggles as they are); one the newly picked model is not offered with is cleared.</summary>
    void Refresh()
    {
        Panel.Visibility = openAi ? Visibility.Visible : Visibility.Collapsed;
        var main = Main;
        if (!openAi || !IsMain(main))
        {
            foreach (var toggle in new[] { fast, ultrafast, daybreak })
            {
                toggle.IsChecked = false;
                toggle.IsEnabled = false;
            }
            return;
        }
        if (ModelNames.VariantId(ids, main, daybreak.IsChecked == true, Speed) is null)
        {
            if (ModelNames.VariantId(ids, main, false, Speed) is not null) daybreak.IsChecked = false;
            else if (ModelNames.VariantId(ids, main, daybreak.IsChecked == true, "") is not null) fast.IsChecked = ultrafast.IsChecked = false;
            else fast.IsChecked = ultrafast.IsChecked = daybreak.IsChecked = false;
        }
        bool Offered(bool withDaybreak, string speed) => ModelNames.VariantId(ids, main, withDaybreak, speed) is not null;
        var day = daybreak.IsChecked == true;
        fast.IsEnabled = fast.IsChecked == true || Offered(day, "fast");
        ultrafast.IsEnabled = ultrafast.IsChecked == true || Offered(day, "ultrafast");
        daybreak.IsEnabled = day || Offered(true, Speed);
        foreach (var toggle in new[] { fast, ultrafast, daybreak })
            toggle.ToolTip = toggle.IsEnabled ? null : T("model.variantMissing");
    }

    /// <summary>The model to save: "" for the default, the id of the picked model with its toggles, or the picked entry as
    /// it is (a Claude or Gemini model, or one set before that the list does not have).</summary>
    public string Value
    {
        get
        {
            var main = Main;
            if (!openAi || !IsMain(main)) return main;
            return ModelNames.VariantId(ids, main, daybreak.IsChecked == true, Speed)
                ?? ModelNames.VariantId(ids, main, false, "")
                ?? ids.FirstOrDefault(id => string.Equals(ModelNames.Variant(id).Main, main, StringComparison.OrdinalIgnoreCase))
                ?? main;
        }
    }
}
