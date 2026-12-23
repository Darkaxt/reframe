using System.IO;

namespace Reframe.Shell.Core;

/// <summary>Ordered explicit Agent input. The host independently checks the bytes and provider.</summary>
public sealed class AgentAttachments
{
    readonly List<byte[]> images = [];
    public const int MaxPixels = 16_000_000;
    public int Count => images.Count;
    public int Remaining => Count >= 20 ? 0 : 2 * 1024 * 1024 - images.Sum(p => p.Length);
    public byte[][] ToArray() => images.ToArray();
    public void Clear() => images.Clear();
    public void Remove(byte[] data) => images.Remove(data);
    public void Add(byte[] data, string? provider = null)
    {
        if (data.Length > Remaining || !IsRaster(data) || (provider == "gemini" && IsGif(data))) throw new InvalidDataException();
        images.Add(data);
    }

    public static bool ShouldPasteImage(bool hasText, bool hasImage) => !hasText && hasImage;
    static bool IsGif(ReadOnlySpan<byte> bytes) => bytes.StartsWith("GIF87a"u8) || bytes.StartsWith("GIF89a"u8);
    public static bool IsRaster(ReadOnlySpan<byte> bytes) => bytes is [137, 80, 78, 71, 13, 10, 26, 10, ..] or [255, 216, 255, ..]
        || IsGif(bytes)
        || (bytes.Length >= 12 && bytes.StartsWith("RIFF"u8) && bytes[8..].StartsWith("WEBP"u8));
}
