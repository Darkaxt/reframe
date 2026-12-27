using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Dragging the separator between two tiles or groups: a live preview, snapped to the grid, kept at the end.</summary>
sealed partial class MainWindow
{
    (string SplitId, int Index, List<double> Before, Box SplitBox, bool Across)? separatorDrag;

    Thumb Separator(string splitId, int index, bool across)
    {
        // .separator: 6px, transparent; hover and drag: border-strong.
        var template = new ControlTemplate(typeof(Thumb));
        var bar = new FrameworkElementFactory(typeof(Border), "Bar");
        bar.SetValue(Border.BackgroundProperty, Brushes.Transparent);
        template.VisualTree = bar;
        foreach (var property in new[] { UIElement.IsMouseOverProperty, Thumb.IsDraggingProperty })
        {
            var trigger = new Trigger { Property = property, Value = true };
            trigger.Setters.Add(new Setter(Border.BackgroundProperty, B("border-strongBrush"), "Bar"));
            template.Triggers.Add(trigger);
        }
        var thumb = new Thumb { Template = template, Cursor = across ? Cursors.SizeWE : Cursors.SizeNS, Focusable = false };
        AutomationProperties.SetName(thumb, "Resize");
        Panel.SetZIndex(thumb, 2);
        thumb.DragStarted += (_, _) =>
        {
            var place = places.Separators.FirstOrDefault(s => s.Split.Id == splitId && s.Index == index);
            if (place is null || !Writable) return;
            separatorDrag = (splitId, index, Layout.ScaleTo100(place.Split.Sizes), place.SplitBox, across);
        };
        thumb.DragDelta += (_, _) =>
        {
            if (separatorDrag is not { } drag) return;
            var p = Mouse.GetPosition(surface);
            var sizes = LayoutGeometry.Drag(drag.Before, drag.Index, drag.SplitBox, drag.Across, drag.Across ? p.X : p.Y);
            // Snapped to the layout's 12-step grid (.layout, padding included), unless Alt is held.
            if (state.Preferences.SnapToGrid && !Keyboard.Modifiers.HasFlag(ModifierKeys.Alt))
                sizes = Snap.SnapSizes(sizes, drag.Before,
                    new Snap.SplitAxis(drag.Across ? drag.SplitBox.X : drag.SplitBox.Y, drag.Across ? drag.SplitBox.Width : drag.SplitBox.Height, LayoutGeometry.SeparatorSize),
                    new Snap.GridAxis(-6, (drag.Across ? surface.ActualWidth : surface.ActualHeight) + 12, Snap.GridSteps));
            var win = Win;
            Win = LayoutActions.Apply(win, new LayoutAction.SplitResize(drag.SplitId, sizes));
            Relayout();
        };
        thumb.DragCompleted += (_, _) =>
        {
            if (separatorDrag is not { } drag) return;
            separatorDrag = null;
            var sizes = (Layout.FindNode(Win.Layout, drag.SplitId) as SplitNode)?.Sizes;
            if (sizes is not null) Act(new LayoutAction.SplitResize(drag.SplitId, [.. sizes]));
        };
        return thumb;
    }
}
