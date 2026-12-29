using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Reframe.Shell.Core;

/// <summary>Files opened without following links, and deleted through the same handle their content was checked with.</summary>
internal static class HeldFile
{
    private const uint GenericRead = 0x8000_0000, GenericWrite = 0x4000_0000, DeleteAccess = 0x0001_0000;
    private const uint ShareRead = 1, ShareWrite = 2, CreateNewFile = 1, OpenExisting = 3;
    private const uint BackupSemantics = 0x0200_0000, OpenReparsePoint = 0x0020_0000;
    private const int FileRenameInfo = 3, FileDispositionInfo = 4;

    /// <summary>Others may only read meanwhile. Deletable also fails while a program that forbids deletion has the file open.</summary>
    internal static FileStream Open(string path, bool deletable)
    {
        var handle = Create(path, deletable ? GenericRead | DeleteAccess : GenericRead, ShareRead, OpenReparsePoint);
        try
        {
            var attributes = File.GetAttributes(handle);
            AgentArchive.CheckKind(attributes, directory: false);
            if (deletable && attributes.HasFlag(FileAttributes.ReadOnly))
                throw new IOException($"{Path.GetFileName(path)} is read-only.");
            return new FileStream(handle, FileAccess.Read);
        }
        catch
        {
            handle.Dispose();
            throw;
        }
    }

    /// <summary>
    /// A new file nobody else can open, marked for deletion from the start: Windows removes it when the stream closes,
    /// also when the process dies, unless Keep was called. An existing file is refused.
    /// </summary>
    internal static FileStream CreateNew(string path)
    {
        var handle = Create(path, GenericRead | GenericWrite | DeleteAccess, share: 0, OpenReparsePoint, CreateNewFile);
        try
        {
            SetDeletion(handle, 1);
            return new FileStream(handle, FileAccess.ReadWrite);
        }
        catch
        {
            handle.Dispose();
            throw;
        }
    }

    /// <summary>The complete file stays when its stream closes.</summary>
    internal static void Keep(FileStream file) => SetDeletion(file.SafeFileHandle, 0);

    /// <summary>Marks this exact file for deletion; it goes when the stream closes.</summary>
    internal static void Delete(FileStream file) => SetDeletion(file.SafeFileHandle, 1);

    /// <summary>
    /// Keeps a CreateNew file and gives it its final name through the handle that wrote it, so no other file can take
    /// its place on the way. An existing target is refused, and this file then goes when its stream closes.
    /// </summary>
    internal static void Publish(FileStream file, string target)
    {
        // FILE_RENAME_INFO: replace (0: never), root folder (none), length in bytes, name and its final zero.
        var name = System.Text.Encoding.Unicode.GetBytes(Verbatim(target));
        var length = 2 * IntPtr.Size;
        var info = new byte[length + sizeof(int) + name.Length + 2 * sizeof(char)];
        BitConverter.TryWriteBytes(info.AsSpan(length), name.Length);
        name.CopyTo(info, length + sizeof(int));
        Keep(file);
        if (SetFileInformationByHandle(file.SafeFileHandle, FileRenameInfo, info, (uint)info.Length)) return;
        var failure = Failure(target);
        Delete(file);
        throw failure;
    }

    private static void SetDeletion(SafeFileHandle file, byte delete)
    {
        if (!SetFileInformationByHandle(file, FileDispositionInfo, ref delete, 1)) throw Failure("The chat file");
    }

    /// <summary>Makes a folder, failing when anything has its name already.</summary>
    internal static void CreateNewDirectory(string path)
    {
        if (!CreateDirectoryW(Verbatim(path), IntPtr.Zero)) throw Failure(path);
    }

    /// <summary>A directory that cannot be renamed, removed or replaced until the handle closes.</summary>
    internal static SafeFileHandle Directory(string path)
    {
        var handle = Create(path, GenericRead, ShareRead | ShareWrite, BackupSemantics | OpenReparsePoint);
        try
        {
            AgentArchive.CheckKind(File.GetAttributes(handle), directory: true);
            return handle;
        }
        catch
        {
            handle.Dispose();
            throw;
        }
    }

    /// <summary>The verbatim prefix lifts the 260-character limit, as .NET does for its own calls.</summary>
    private static string Verbatim(string path)
    {
        var full = Path.GetFullPath(path);
        return full.StartsWith(@"\\", StringComparison.Ordinal) ? full : @"\\?\" + full;
    }

    private static SafeFileHandle Create(string path, uint access, uint share, uint flags, uint disposition = OpenExisting)
    {
        var handle = CreateFileW(Verbatim(path), access, share, IntPtr.Zero, disposition, flags, IntPtr.Zero);
        if (!handle.IsInvalid) return handle;
        var failure = Failure(path);
        handle.Dispose();
        throw failure;
    }

    private static Exception Failure(string path)
    {
        var code = Marshal.GetLastPInvokeError();
        var message = $"{Path.GetFileName(path)}: {Marshal.GetPInvokeErrorMessage(code)}";
        return code switch
        {
            2 or 3 => new FileNotFoundException(message),
            5 => new UnauthorizedAccessException(message),
            _ => new IOException(message, unchecked((int)0x8007_0000) | code),
        };
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CreateDirectoryW(string path, IntPtr security);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetFileInformationByHandle(SafeFileHandle file, int kind, ref byte info, uint size);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetFileInformationByHandle(SafeFileHandle file, int kind, byte[] info, uint size);
}

/// <summary>A folder and its parents up to a root, none of them a link, held in place until disposed.</summary>
internal sealed class HeldFolder : IDisposable
{
    private readonly List<SafeFileHandle> handles = [];

    internal string FullPath { get; private set; }

    private HeldFolder(string root) => FullPath = root;

    /// <summary>A folder made here; an existing one is refused.</summary>
    internal static HeldFolder CreateNew(string parent, string name)
    {
        HeldFile.CreateNewDirectory(Path.Combine(parent, name));
        return Open(parent, [name], create: false) ?? throw new IOException("The new folder is gone.");
    }

    /// <summary>Null when a folder is missing and create is false.</summary>
    internal static HeldFolder? Open(string root, string[] children, bool create)
    {
        var folder = new HeldFolder(root);
        try
        {
            folder.handles.Add(HeldFile.Directory(root));
            foreach (var child in children)
            {
                folder.FullPath = Path.Combine(folder.FullPath, child);
                if (AgentArchive.Attributes(folder.FullPath) is null)
                {
                    if (!create)
                    {
                        folder.Dispose();
                        return null;
                    }
                    Directory.CreateDirectory(folder.FullPath);
                }
                folder.handles.Add(HeldFile.Directory(folder.FullPath));
            }
            return folder;
        }
        catch
        {
            folder.Dispose();
            throw;
        }
    }

    public void Dispose()
    {
        foreach (var handle in handles) handle.Dispose();
        handles.Clear();
    }
}
