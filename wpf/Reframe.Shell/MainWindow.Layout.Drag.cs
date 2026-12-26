using System.Windows;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A drag of a tile's or a group's header (dnd.ts): the node, where it began, whether it moved yet.</summary>
sealed record HeaderDrag(string Key, bool Group, Point Start, UIElement Source)
{
    public bool Moving { get; set; }
    public DropTarget? Target { get; set; }
}

public partial class MainWindow
{
    readonly Border dropPreview = new() { IsHitTestVisible = false, Visibility = Visibility.Collapsed };
    HeaderDrag? headerDrag;

    /// <summary>A header drags its tile or group (dnd.ts). WPF cannot draw over the terminals' native windows, so while
    /// a drag is on they are hidden (the tiles show their background) and the drop preview is drawn where they were.</summary>
    void HeaderDragSource(FrameworkElement head, string key, bool group)
    {
        head.MouseLeftButtonDown += (_, e) =>
        {
            if (!Writable || e.ClickCount > 1) return;
            headerDrag = new HeaderDrag(key, group, e.GetPosition(surface), head);
            head.CaptureMouse();
        };
        head.MouseMove += (_, e) =>
        {
            if (headerDrag is not { } drag || drag.Source != head) return;
            var p = e.GetPosition(surface);
            if (!drag.Moving)
            {
                if (Math.Abs(p.X - drag.Start.X) < 4 && Math.Abs(p.Y - drag.Start.Y) < 4) return;
                drag.Moving = true;
                SetTerminalsShown(false);
                Dragged(drag)?.SetValue(OpacityProperty, 0.5);
            }
            drag.Target = LayoutGeometry.TargetAt(places, drag.Key, drag.Group, p.X, p.Y, out var preview);
            if (drag.Target is null) dropPreview.Visibility = Visibility.Collapsed;
            else
            {
                Put(dropPreview, preview);
                dropPreview.Visibility = Visibility.Visible;
            }
        };
        head.MouseLeftButtonUp += (_, e) =>
        {
            if (headerDrag is not { } drag || drag.Source != head) return;
            // Its size as the new window's (tearOut), taken before the drag ends.
            var size = Dragged(drag) is FrameworkElement dragged ? new Size(dragged.ActualWidth, dragged.ActualHeight) : (Size?)null;
            head.ReleaseMouseCapture();
            if (!drag.Moving) return;
            if (drag.Target is { } target) Act(new LayoutAction.NodeMove(drag.Key, target));
            // Let go outside the window: to another window of the shell's, or into a window of its own (dnd.ts).
            else if (!IsInside(e.GetPosition(this))) shell.DropOutside(WindowId, drag.Key, ScreenPoint(e.GetPosition(this)), size);
        };
        head.LostMouseCapture += (_, _) => EndHeaderDrag(head);
    }

    UIElement? Dragged(HeaderDrag drag) =>
        drag.Group ? frames.GetValueOrDefault(drag.Key) : tiles.GetValueOrDefault(drag.Key["tile:".Length..])?.Ring;

    void EndHeaderDrag(FrameworkElement head)
    {
        if (headerDrag is not { } drag || drag.Source != head) return;
        headerDrag = null;
        dropPreview.Visibility = Visibility.Collapsed;
        if (!drag.Moving) return;
        foreach (var view in tiles.Values) view.Ring.Opacity = 1;
        foreach (var frame in frames.Values) frame.Opacity = 1;
        SetTerminalsShown(true);
    }

    void SetTerminalsShown(bool shown)
    {
        foreach (var view in tiles.Values)
            if (view.Control is { } control) control.Visibility = shown ? Visibility.Visible : Visibility.Hidden;
    }
}
