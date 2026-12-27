namespace Reframe.Shell.Core;

/// <summary>How wide the chat view's column may get (a preference).</summary>
public enum ChatWidth { Comfortable, Wide, Full }

public static class ChatWidths
{
    public static readonly IReadOnlyList<string> Names = ["comfortable", "wide", "full"];

    public static double Pixels(this ChatWidth width) => width switch { ChatWidth.Wide => 1152, ChatWidth.Full => double.PositiveInfinity, _ => 860 };

    public static ChatWidth Parse(string? text) => text switch { "wide" => ChatWidth.Wide, "full" => ChatWidth.Full, _ => ChatWidth.Comfortable };
}
