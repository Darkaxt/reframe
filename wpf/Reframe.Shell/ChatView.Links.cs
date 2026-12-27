using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Links, paths and pictures in messages. <see cref="LocalFile"/> decides by the text alone what may be touched:
/// nothing on a network, a device or in WSL is looked up, and no web picture is fetched.</summary>
sealed partial class ChatView
{
    const long MostPicture = 40L * 1024 * 1024;

    /// <summary>What opens a file or an address (the tests put their own here).</summary>
    internal static Action<ProcessStartInfo> Launch { get; set; } = info => Process.Start(info)?.Dispose();

    LocalFile FileOf(string target) => LocalFile.Of(target, thread.Folder());

    Inline Linked(Inline words, string target)
    {
        if (target.StartsWith("mailto:", StringComparison.OrdinalIgnoreCase)) return WebLink(words, target);
        var file = FileOf(target);
        return file.Kind switch
        {
            PathKind.Web => WebLink(words, file.Path),
            PathKind.Local => FileLink(words, file),
            PathKind.None => words,
            _ => new Span(words) { ToolTip = target, ContextMenu = MenuOf([("Copy path", () => ToClipboard(target))]) },
        };
    }

    static ContextMenu MenuOf(IReadOnlyList<(string Name, Action Do)> items) =>
        ShellMenus.Build(items.Select(i => new MenuSpec("normal", i.Name, Action: i.Name)), _ => true, name => items.First(i => i.Name == name).Do());

    static Hyperlink LinkOf(Inline words, string tip, Action open, IReadOnlyList<(string, Action)> menu)
    {
        var link = new Hyperlink(words) { ToolTip = tip, Foreground = B("providerGeminiBrush"), Cursor = Cursors.Hand, FocusVisualStyle = S("FocusRing"), ContextMenu = MenuOf(menu) };
        link.Click += (_, _) => open();
        return link;
    }

    static Hyperlink WebLink(Inline words, string address) => LinkOf(words, address, () => Browse(address), [("Open", () => Browse(address)), ("Copy address", () => ToClipboard(address))]);

    static void Browse(string address)
    {
        if (!Uri.TryCreate(address, UriKind.Absolute, out var uri) || uri.Scheme is not ("http" or "https" or "mailto")) return;
        try { Launch(new ProcessStartInfo(uri.AbsoluteUri) { UseShellExecute = true }); }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException) { }
    }

    Hyperlink FileLink(Inline words, LocalFile file) => LinkOf(words, file.Path, () => _ = OpenAsync(file.Path, false), FileChoices(file));

    ContextMenu FileMenu(LocalFile file) => MenuOf(FileChoices(file));

    List<(string, Action)> FileChoices(LocalFile file) =>
    [
        ("Open", () => _ = OpenAsync(file.Path, false)), ("Show in folder", () => _ = OpenAsync(file.Path, true)),
        ("Copy full path", () => ToClipboard(file.Path)), ("Copy relative path", () => ToClipboard(LocalFile.Relative(file.Path, thread.Folder()))),
    ];

    /// <summary>Opens a document, a picture or a folder; whatever Windows would run is shown in its folder instead.</summary>
    internal async Task OpenAsync(string path, bool inFolder)
    {
        var (file, folder) = await Task.Run(() => (File.Exists(path), Directory.Exists(path)));
        if (!file && !folder)
        {
            Tell($"{path} is not there (any more).");
            return;
        }
        try
        {
            if (file && !inFolder && LocalFile.Opens(path)) Launch(new ProcessStartInfo(path) { UseShellExecute = true });
            else if (folder && !inFolder) Launch(new ProcessStartInfo("explorer.exe", $"\"{path}\""));
            else Launch(new ProcessStartInfo("explorer.exe", $"/select,\"{path}\""));
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            Tell($"{path} could not be opened: {e.Message}");
        }
    }

    /// <summary>Paths written as code or in your messages become links where something is there.</summary>
    async Task LinkWhatExists(List<(Span Place, string Path)> paths)
    {
        var files = paths.Select(p => FileOf(p.Path)).ToList();
        if (files.TrueForAll(f => f.Kind != PathKind.Local)) return;
        var there = await Task.Run(() => files.ConvertAll(f => f.Kind == PathKind.Local && (File.Exists(f.Path) || Directory.Exists(f.Path))));
        for (var n = 0; n < paths.Count; n++)
        {
            if (!there[n] || paths[n].Place.Inlines.FirstInline is not { } words) continue;
            var place = paths[n].Place;
            place.Inlines.Clear();
            place.Inlines.Add(FileLink(words, files[n]));
        }
    }

    // ---------- pictures ----------

    /// <summary>A picture file on this computer is shown; any other is a link with its description.</summary>
    Inline PictureIn(MdSpan span, string target)
    {
        var file = FileOf(target);
        var name = span.Text.Length > 0 ? span.Text : "picture";
        if (file.Kind != PathKind.Local || !LocalFile.IsPicture(file.Path)) return Linked(new Run(name), target);
        return new InlineUIContainer(Picture(file.Path, 360, name)) { BaselineAlignment = BaselineAlignment.Bottom };
    }

    /// <summary>A picture from its file or its base64 data, read off the UI thread; a click enlarges it.</summary>
    FrameworkElement Picture(string source, double height, string name)
    {
        var image = new Image { MaxHeight = height, Stretch = Stretch.Uniform, StretchDirection = StretchDirection.DownOnly, HorizontalAlignment = HorizontalAlignment.Left };
        Button button = null!;
        button = Bare(image, name, () => _ = EnlargeAsync(), "Click to enlarge");
        button.HorizontalAlignment = HorizontalAlignment.Left;
        button.HorizontalContentAlignment = HorizontalAlignment.Left;
        button.Margin = new Thickness(0, 2, 0, 6);
        _ = ShowAsync();
        return button;

        async Task ShowAsync()
        {
            if (await Task.Run(() => Decode(source, (int)height * 2)) is { } bitmap) image.Source = bitmap;
            else
            {
                button.Content = Text($"{name}: the picture could not be read", wrap: true);
                button.IsEnabled = false;
            }
        }

        async Task EnlargeAsync()
        {
            if (await Task.Run(() => Decode(source, 0)) is { } whole) ImageViewer.Open(button, whole);
        }
    }

    static BitmapSource? Decode(string source, int most)
    {
        try
        {
            Stream Open()
            {
                if (source.Length >= 1024 || !Path.IsPathRooted(source)) return new MemoryStream(Convert.FromBase64String(source));
                var file = new FileStream(source, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
                if (file.Length <= MostPicture) return file;
                file.Dispose();
                throw new IOException("too large");
            }
            using var first = Open();
            var high = BitmapDecoder.Create(first, BitmapCreateOptions.DelayCreation | BitmapCreateOptions.IgnoreColorProfile, BitmapCacheOption.None).Frames[0].PixelHeight;
            using var stream = Open();
            var bitmap = new BitmapImage();
            bitmap.BeginInit();
            bitmap.CacheOption = BitmapCacheOption.OnLoad;
            if (most > 0 && high > most) bitmap.DecodePixelHeight = most;
            bitmap.StreamSource = stream;
            bitmap.EndInit();
            bitmap.Freeze();
            return bitmap;
        }
        catch (Exception e) when (e is FormatException or NotSupportedException or IOException or UnauthorizedAccessException or ArgumentException or OverflowException
            or InvalidOperationException or System.Runtime.InteropServices.COMException)
        {
            return null;
        }
    }
}
