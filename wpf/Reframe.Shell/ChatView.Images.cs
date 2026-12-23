using System.IO;
using System.Runtime.CompilerServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ChatView
{
    Button AttachmentPicker(TextBox input, TextBlock status, WrapPanel tray, AgentAttachments pictures, Action Armed, bool enabled)
    {
        void Attach(string name, string? file = null)
        {
            if (!input.IsEnabled) return;
            try
            {
                int left = pictures.Remaining;
                if (left <= 0) throw new InvalidDataException();
                byte[] data;
                if (file is not null)
                {
                    using var stream = File.OpenRead(file);
                    if (stream.Length > left) throw new InvalidDataException();
                    data = new byte[(int)stream.Length];
                    stream.ReadExactly(data);
                }
                else
                {
                    var bitmap = Clipboard.GetImage() ?? throw new InvalidDataException();
                    if ((long)bitmap.PixelWidth * bitmap.PixelHeight > AgentAttachments.MaxPixels) throw new InvalidDataException();
                    var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                    encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bitmap));
                    using var buffer = new MemoryStream();
                    encoder.Save(buffer);
                    if (buffer.Length > left) throw new InvalidDataException();
                    data = buffer.ToArray();
                }
                pictures.Add(data, providerOf());
                var chip = new Button { Content = name + "  ×", ToolTip = "Remove " + name, MaxWidth = 180, Margin = new Thickness(2) };
                chip.Click += (_, _) => { pictures.Remove(data); tray.Children.Remove(chip); Armed(); input.Focus(); };
                Armed();
                tray.Children.Add(chip);
            }
            catch (Exception ex) when (ex is IOException or InvalidDataException or UnauthorizedAccessException or NotSupportedException or ArgumentException or System.Runtime.InteropServices.COMException)
            {
                status.Text = providerOf() == "gemini"
                    ? "Not added: Gemini accepts PNG, JPEG or WebP (20 images, 2 MiB total)."
                    : "Not added: use PNG, JPEG, GIF or WebP (20 images, 2 MiB total).";
            }
        }
        if (enabled) input.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != Key.V || Keyboard.Modifiers != ModifierKeys.Control) return;
            try
            {
                if (!AgentAttachments.ShouldPasteImage(Clipboard.ContainsText(), Clipboard.ContainsImage())) return;
                e.Handled = true;
                status.Text = "";
                Attach("Clipboard image");
            }
            catch (System.Runtime.InteropServices.COMException) { status.Text = "Clipboard unavailable."; }
        };
        var plus = IconChip("\uE710", "Add files: their paths are put in the message");
        if (enabled)
        {
            plus.ToolTip = "Attach images (20 images, 2 MiB total) or insert file paths";
            System.Windows.Automation.AutomationProperties.SetName(plus, "Attach images or files");
        }
        plus.Click += (_, _) =>
        {
            if (!input.IsEnabled) return;
            var dialog = new Microsoft.Win32.OpenFileDialog { Multiselect = true, Title = "Add files to the message" };
            if (enabled) dialog.Filter = providerOf() == "gemini"
                ? "Attach images|*.png;*.jpg;*.jpeg;*.webp|Insert paths only|*.*"
                : "Attach images|*.png;*.jpg;*.jpeg;*.gif;*.webp|Insert paths only|*.*";
            if (dialog.ShowDialog() != true) return;
            if (enabled && dialog.FilterIndex == 1)
            {
                status.Text = "";
                foreach (var file in dialog.FileNames) Attach(Path.GetFileName(file), file);
                input.Focus();
                return;
            }
            input.SelectedText = string.Join(" ", dialog.FileNames.Select(f => f.Contains(' ') ? "\"" + f + "\"" : f)) + " ";
            input.CaretIndex = input.SelectionStart + input.SelectionLength;
            input.Focus();
        };
        return plus;
    }

    // Redraws need fresh elements, not fresh decodes. Dropping the item releases the cache.
    readonly ConditionalWeakTable<UserMessageItem, Dictionary<int, BitmapImage?>> previews = new();
    Image? Picture(UserMessageItem user, int index)
    {
        var cache = previews.GetOrCreateValue(user);
        if (!cache.TryGetValue(index, out var bitmap))
            cache[index] = bitmap = DecodePicture(user.Images[index], user.MovedImages?.Contains(index) == true);
        if (bitmap is null) return null;
        var image = new Image
        {
            Source = bitmap, MaxHeight = 260, Stretch = Stretch.Uniform, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 0, 0, 6),
            Cursor = Cursors.Hand, ToolTip = "Click to enlarge",
        };
        image.MouseLeftButtonUp += (_, _) => ImageViewer.Open(image, bitmap);
        return image;
    }

    static BitmapImage? DecodePicture(string base64OrFile, bool moved)
    {
        try
        {
            var bytes = moved ? File.ReadAllBytes(base64OrFile) : Convert.FromBase64String(base64OrFile);
            if (!AgentAttachments.IsRaster(bytes)) return null;
            using var stream = new MemoryStream(bytes);
            var frame = BitmapFrame.Create(stream, BitmapCreateOptions.DelayCreation, BitmapCacheOption.None);
            if ((long)frame.PixelWidth * frame.PixelHeight > AgentAttachments.MaxPixels) return null;
            var bitmap = new BitmapImage();
            bitmap.BeginInit();
            bitmap.CacheOption = BitmapCacheOption.OnLoad;
            if (frame.PixelWidth > 1280 || frame.PixelHeight > 1280)
            {
                if (frame.PixelWidth > frame.PixelHeight) bitmap.DecodePixelWidth = 1280;
                else bitmap.DecodePixelHeight = 1280;
            }
            bitmap.StreamSource = new MemoryStream(bytes);
            bitmap.EndInit();
            bitmap.Freeze();
            return bitmap;
        }
        catch (Exception error) when (error is FormatException or NotSupportedException or IOException or UnauthorizedAccessException or ArgumentException or InvalidOperationException or System.Runtime.InteropServices.COMException or OverflowException)
        {
            return null;
        }
    }
}
