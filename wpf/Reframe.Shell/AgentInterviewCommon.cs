// Shared helpers for native modeless interview and plan review windows (#401).
using System.IO;
using System.Text;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static class AgentInterviewCommon
{
    internal static readonly Thickness ButtonPadding = new(12, 6, 12, 6);
    internal static readonly FontFamily MonoFont = new("Consolas");
    internal const int MaxPlanBytes = 32 * 1024;
    internal const int MaxFeedbackBytes = 8192;

    internal static string NormalizeLineEndings(string text) => text.Replace("\r\n", "\n");

    internal static int Utf8ByteCount(string text) => Encoding.UTF8.GetByteCount(text);

    /// <summary>Matches the strict Rust display/packet control predicate (including U+061C, U+200E, U+200F, bidi controls).</summary>
    internal static bool IsUnsafeDisplayChar(char c) =>
        (char.IsControl(c) && c is not ('\n' or '\t'))
        || c is '\u061C' or '\u200E' or '\u200F'
        || c is >= '\u202A' and <= '\u202E'
        || c is >= '\u2066' and <= '\u2069';

    internal static bool ContainsUnsafeDisplayChar(string normalizedText)
    {
        foreach (var c in normalizedText)
            if (IsUnsafeDisplayChar(c)) return true;
        return false;
    }

    /// <summary>Returns the 1-based line number of the first unsafe character in normalized LF text, or null.</summary>
    internal static int? FindUnsafeDisplayCharLine(string normalizedText)
    {
        var line = 1;
        foreach (var c in normalizedText)
        {
            if (c == '\n') { line++; continue; }
            if (IsUnsafeDisplayChar(c)) return line;
        }
        return null;
    }

    internal static TextBlock ErrorText(string automationId)
    {
        var tb = new TextBlock
        {
            Text = "",
            TextWrapping = TextWrapping.Wrap,
            FontWeight = FontWeights.SemiBold,
            Foreground = Brushes.Firebrick,
            Visibility = Visibility.Collapsed,
        };
        AutomationProperties.SetAutomationId(tb, automationId);
        return tb;
    }

    internal static void SetError(TextBlock block, string? message)
    {
        var text = message ?? "";
        block.Text = text;
        block.Visibility = string.IsNullOrEmpty(text) ? Visibility.Collapsed : Visibility.Visible;
    }

    internal static Window CreateWindow(Window owner, string title, double width, double height, double minWidth, double minHeight, string automationId)
    {
        var window = new Window
        {
            Owner = owner,
            Title = title,
            Width = width,
            Height = height,
            MinWidth = minWidth,
            MinHeight = minHeight,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            ShowInTaskbar = false,
        };
        AutomationProperties.SetAutomationId(window, automationId);
        AutomationProperties.SetName(window, title);
        return window;
    }

    /// <summary>Creates a TextBlock so WPF never interprets underscores as access keys.</summary>
    internal static TextBlock Text(string value, bool bold = false, double? fontSize = null, bool muted = false)
    {
        var tb = new TextBlock
        {
            Text = value,
            TextWrapping = TextWrapping.Wrap,
            FontWeight = bold ? FontWeights.SemiBold : FontWeights.Normal,
        };
        if (fontSize is { } fs) tb.FontSize = fs;
        if (muted) tb.Opacity = 0.72;
        return tb;
    }

    /// <summary>Creates a Button with literal TextBlock content (no access-key mnemonic parsing).</summary>
    internal static Button LiteralButton(string label, string automationId, string? automationName = null)
    {
        var btn = new Button
        {
            Content = new TextBlock { Text = label, TextWrapping = TextWrapping.NoWrap },
            Padding = ButtonPadding,
        };
        AutomationProperties.SetAutomationId(btn, automationId);
        AutomationProperties.SetName(btn, automationName ?? label);
        return btn;
    }

    // UI Automation Toggle changes IsChecked without raising Click.
    internal static void OnToggle(CheckBox box, Action<bool> changed)
    {
        box.Checked += (_, _) => changed(true);
        box.Unchecked += (_, _) => changed(false);
    }

    internal static TextBox ExactSourceBox(string text, string automationId, string automationName, bool readOnly = true)
    {
        var box = new TextBox
        {
            Text = text,
            IsReadOnly = readOnly,
            AcceptsReturn = true,
            AcceptsTab = !readOnly,
            FontFamily = MonoFont,
            FontSize = 12.5,
            TextWrapping = TextWrapping.NoWrap,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
            Padding = new Thickness(8),
        };
        AutomationProperties.SetAutomationId(box, automationId);
        AutomationProperties.SetName(box, automationName);
        return box;
    }

    internal static UIElement InertPreview(string text, bool highlight, bool isHtmlFormat, bool showSource, string automationId, bool fixedPitch = false)
    {
        if (isHtmlFormat || showSource)
        {
            var box = ExactSourceBox(text, automationId, isHtmlFormat ? "HTML fragment source" : "Exact source", readOnly: true);
            box.BorderThickness = new Thickness(1);
            return box;
        }
        var md = ChatView.InterviewMarkdown(text, highlight, fixedPitch);
        AutomationProperties.SetAutomationId(md, automationId);
        AutomationProperties.SetName(md, "Formatted preview");
        return new ScrollViewer
        {
            Content = md,
            // Match the document's theme and measure the wrapping RichTextBox at the viewport width.
            Background = (Brush)Application.Current.FindResource("terminalBrush"),
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Padding = new Thickness(6),
        };
    }

    /// <summary>Parses ASCII 1-9 or full-width １-９ into 0-based index (0..8), or -1.</summary>
    internal static int DigitIndex(string text)
    {
        if (string.IsNullOrEmpty(text) || text.Length != 1) return -1;
        var c = text[0];
        if (c is >= '1' and <= '9') return c - '1';
        if (c is >= '\uFF11' and <= '\uFF19') return c - '\uFF11';
        return -1;
    }

    /// <summary>Wires single-fire completion on Window.Closed without DialogResult or ShowDialog.</summary>
    internal static Action<JsonObject?> AttachCompletion(Window window, Action<JsonObject?> complete)
    {
        JsonObject? pending = null;
        var fired = false;
        window.Closed += (_, _) =>
        {
            if (fired) return;
            fired = true;
            complete(pending);
        };
        return result =>
        {
            if (fired) return;
            pending = result;
            window.Close();
        };
    }

    internal static bool IsTextInputFocused() => Keyboard.FocusedElement is TextBoxBase;
}

/// <summary>Per-question or plan-review image attachment strip (paste, add file, list, remove).</summary>
sealed class InterviewImageBar
{
    readonly string provider;
    readonly AgentAttachments attachments;
    readonly List<(string Name, byte[] Data)> items = [];
    readonly WrapPanel tray = new() { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 4, 0, 0) };
    readonly TextBlock status = AgentInterviewCommon.Text("", muted: true);
    readonly Action onChanged;
    int nextChipId;

    public FrameworkElement Root { get; }
    public int Count => items.Count;

    public InterviewImageBar(string provider, string automationPrefix, Action onChanged, AgentAttachments? sharedAttachments = null)
    {
        this.provider = provider;
        this.attachments = sharedAttachments ?? new();
        this.onChanged = onChanged;

        var panel = new StackPanel { Margin = new Thickness(0, 6, 0, 0) };
        var row = new StackPanel { Orientation = Orientation.Horizontal };
        var addBtn = AgentInterviewCommon.LiteralButton("Add image...", $"{automationPrefix}_AddImage", "Add image attachment");
        addBtn.Padding = new Thickness(8, 3, 8, 3);
        addBtn.Click += (_, _) => PickFiles();

        var pasteBtn = AgentInterviewCommon.LiteralButton("Paste image", $"{automationPrefix}_PasteImage", "Paste image from clipboard");
        pasteBtn.Padding = new Thickness(8, 3, 8, 3);
        pasteBtn.Margin = new Thickness(6, 0, 0, 0);
        pasteBtn.Click += (_, _) => TryPasteFromClipboard(reportMissing: true);

        row.Children.Add(addBtn);
        row.Children.Add(pasteBtn);
        panel.Children.Add(row);
        panel.Children.Add(tray);
        status.Margin = new Thickness(0, 2, 0, 0);
        AutomationProperties.SetAutomationId(status, $"{automationPrefix}_ImageStatus");
        panel.Children.Add(status);
        Root = panel;
    }

    public void AttachPasteHandler(UIElement target)
    {
        target.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != Key.V || Keyboard.Modifiers != ModifierKeys.Control) return;
            try
            {
                if (!AgentAttachments.ShouldPasteImage(Clipboard.ContainsText(), Clipboard.ContainsImage())) return;
                e.Handled = true;
                TryPasteFromClipboard(reportMissing: false);
            }
            catch (System.Runtime.InteropServices.COMException)
            {
                status.Text = "Clipboard unavailable.";
            }
        };
    }

    public JsonArray? ToBase64Array()
    {
        if (items.Count == 0) return null;
        var arr = new JsonArray();
        foreach (var (_, data) in items) arr.Add(Convert.ToBase64String(data));
        return arr;
    }

    public void Clear()
    {
        foreach (var (_, data) in items) attachments.Remove(data);
        items.Clear();
        tray.Children.Clear();
        status.Text = "";
        onChanged();
    }

    public void RestoreBase64Images(JsonArray? encoded)
    {
        if (encoded is null) return;
        foreach (var node in encoded)
        {
            if ((string?)node is not { Length: > 0 } b64) continue;
            try
            {
                var data = Convert.FromBase64String(b64);
                AddBytes($"Image #{items.Count + 1}", data, notify: false);
            }
            catch (Exception ex) when (ex is FormatException or InvalidDataException)
            {
                status.Text = "Some previous image attachments could not be restored.";
            }
        }
    }

    void PickFiles()
    {
        var dialog = new Microsoft.Win32.OpenFileDialog
        {
            Multiselect = true,
            Title = "Attach images",
            Filter = provider == "gemini"
                ? "Images|*.png;*.jpg;*.jpeg;*.webp"
                : "Images|*.png;*.jpg;*.jpeg;*.gif;*.webp",
        };
        if (dialog.ShowDialog() != true) return;
        status.Text = "";
        foreach (var file in dialog.FileNames) AddFromFile(file);
    }

    void AddFromFile(string file)
    {
        try
        {
            var left = attachments.Remaining;
            if (left <= 0) throw new InvalidDataException();
            using var stream = File.OpenRead(file);
            if (stream.Length > left) throw new InvalidDataException();
            var data = new byte[(int)stream.Length];
            stream.ReadExactly(data);
            AddBytes(Path.GetFileName(file), data);
        }
        catch (Exception ex) when (ex is IOException or InvalidDataException or UnauthorizedAccessException or NotSupportedException or ArgumentException)
        {
            ReportLimitError();
        }
    }

    void TryPasteFromClipboard(bool reportMissing)
    {
        try
        {
            status.Text = "";
            var bitmap = Clipboard.GetImage();
            if (bitmap is null)
            {
                if (reportMissing) status.Text = "No image on clipboard.";
                return;
            }
            if ((long)bitmap.PixelWidth * bitmap.PixelHeight > AgentAttachments.MaxPixels) throw new InvalidDataException();
            var encoder = new PngBitmapEncoder();
            encoder.Frames.Add(BitmapFrame.Create(bitmap));
            using var buffer = new MemoryStream();
            encoder.Save(buffer);
            if (buffer.Length > attachments.Remaining) throw new InvalidDataException();
            AddBytes($"Clipboard #{items.Count + 1}", buffer.ToArray());
        }
        catch (Exception ex) when (ex is IOException or InvalidDataException or NotSupportedException or ArgumentException or System.Runtime.InteropServices.COMException)
        {
            ReportLimitError();
        }
    }

    void AddBytes(string name, byte[] data, bool notify = true)
    {
        attachments.Add(data, provider);
        var entry = (name, data);
        items.Add(entry);
        var chip = AgentInterviewCommon.LiteralButton($"{name}  ×", $"RemoveImage_{++nextChipId}", $"Remove {name}");
        chip.Padding = new Thickness(6, 2, 6, 2);
        chip.Margin = new Thickness(0, 2, 4, 2);
        chip.ToolTip = $"Remove {name}";
        chip.Click += (_, _) =>
        {
            attachments.Remove(data);
            items.Remove(entry);
            tray.Children.Remove(chip);
            status.Text = "";
            onChanged();
        };
        tray.Children.Add(chip);
        if (notify) onChanged();
    }

    void ReportLimitError()
    {
        status.Text = provider == "gemini"
            ? "Not added: Gemini accepts PNG, JPEG or WebP (20 images, 2 MiB total)."
            : "Not added: use PNG, JPEG, GIF or WebP (20 images, 2 MiB total).";
    }
}
