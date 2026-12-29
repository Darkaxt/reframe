using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>
/// The sealed binding beside a saved tool result, as rust/reframe-agent/src/resource_store.rs writes and checks it
/// (Binding::receipt and verified): it proves which conversation, identifier, extension and content belong together.
/// The current permissions of its tool and servers decide only about reading, not about ownership.
/// </summary>
internal static class AgentReceipt
{
    private const string Magic = "reframe-mcp-result-2";
    private const int MaxSeal = 64 * 1024, MaxName = 512;
    private static readonly string[] Helpers = ["ReadMcpResourceTool", "ListMcpResourcesTool"];
    private static readonly UTF8Encoding Utf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);

    /// <summary>Refuses unless this receipt binds exactly this data file, with this content, to this conversation.</summary>
    internal static void Require(Stream receipt, AgentMember data, string conversation)
    {
        if (!Binds(Unseal(receipt), data, conversation))
            throw new InvalidDataException($"The saved resource {data.Name} was changed or belongs to another conversation. It was left unchanged.");
    }

    private static bool Binds(byte[]? plain, AgentMember data, string conversation)
    {
        if (plain is null) return false;
        try
        {
            // Magic, session, identifier, extension, kind, tool, size, digest, servers.
            var fields = Utf8.GetString(plain).Split('\n', 9);
            return fields.Length == 9
                && fields[0] == Magic && fields[1] == conversation
                && $"{fields[2]}.{fields[3]}" == data.Name
                && fields[4] is "output" or "content"
                && fields[6] == data.Bytes.ToString(CultureInfo.InvariantCulture)
                && fields[7] == data.Sha256.ToLowerInvariant()
                && Source(fields[5], fields[8]);
        }
        catch (Exception e) when (e is ArgumentException or JsonException or InvalidOperationException)
        {
            return false;
        }
    }

    /// <summary>Binding::new: the tool and its servers, sorted, without repeats and in the one form Rust writes.</summary>
    private static bool Source(string helper, string json)
    {
        if (JsonSerializer.Deserialize<string?[]>(json) is not { Length: > 0 } servers) return false;
        byte[]? last = null;
        foreach (var server in servers)
        {
            if (string.IsNullOrEmpty(server)) return false;
            var name = Utf8.GetBytes(server);
            if (name.Length > MaxName || last is not null && last.AsSpan().SequenceCompareTo(name) >= 0) return false;
            last = name;
        }
        if (Utf8.GetByteCount(helper) > MaxName || json != $"[{string.Join(',', servers.Select(s => Quote(s!)))}]") return false;
        if (Helpers.Contains(helper)) return true;
        // An ordinary tool belongs to exactly one server.
        var prefix = $"mcp__{servers[0]}__";
        return servers.Length == 1 && helper.Length > prefix.Length && helper.StartsWith(prefix, StringComparison.Ordinal)
            && helper[prefix.Length..].All(c => char.IsAsciiLetterOrDigit(c) || c is '_' or '-');
    }

    /// <summary>A JSON string as serde_json writes it: only quotes, backslashes and control characters are escaped.</summary>
    private static string Quote(string text)
    {
        var quoted = new StringBuilder("\"");
        foreach (var c in text)
            quoted.Append(c switch
            {
                '"' => "\\\"",
                '\\' => "\\\\",
                '\b' => "\\b",
                '\t' => "\\t",
                '\n' => "\\n",
                '\f' => "\\f",
                '\r' => "\\r",
                < ' ' => $"\\u{(int)c:x4}",
                _ => c.ToString(),
            });
        return quoted.Append('"').ToString();
    }

    /// <summary>Null when it is too large, damaged or not sealed for this Windows account.</summary>
    private static byte[]? Unseal(Stream receipt)
    {
        var content = new byte[MaxSeal + 1];
        var length = receipt.ReadAtLeast(content, content.Length, throwOnEndOfStream: false);
        if (length is 0 or > MaxSeal) return null;
        var pin = GCHandle.Alloc(content, GCHandleType.Pinned);
        try
        {
            var input = new Blob { Size = length, Data = pin.AddrOfPinnedObject() };
            if (!CryptUnprotectData(ref input, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, UiForbidden, out var output)) return null;
            try
            {
                var plain = new byte[output.Size];
                if (plain.Length > 0) Marshal.Copy(output.Data, plain, 0, plain.Length);
                return plain;
            }
            finally
            {
                LocalFree(output.Data);
            }
        }
        finally
        {
            pin.Free();
        }
    }

    private const uint UiForbidden = 1;

    [StructLayout(LayoutKind.Sequential)]
    private struct Blob
    {
        public int Size;
        public IntPtr Data;
    }

    [DllImport("crypt32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptUnprotectData(ref Blob input, IntPtr description, IntPtr entropy, IntPtr reserved, IntPtr prompt, uint flags, out Blob output);

    [DllImport("kernel32.dll", ExactSpelling = true)]
    private static extern IntPtr LocalFree(IntPtr memory);
}
