using System.Diagnostics;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The folder a host runs from: made for the files it needs, its page gate brought up to date whenever it is used.</summary>
public sealed class HostCopyTests : IDisposable
{
    readonly string dir = Directory.CreateTempSubdirectory("reframe-host-copy-").FullName;

    string Source => Path.Combine(dir, "source");
    string Root => Path.Combine(dir, "runtimes");
    string Shipped => Path.Combine(Source, HostLauncher.PageGate);
    static string Gate(string copy) => Path.Combine(copy, HostLauncher.PageGate);

    public HostCopyTests()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(Shipped)!);
        foreach (var file in HostLauncher.Files) File.WriteAllText(Path.Combine(Source, file), "1");
        File.WriteAllText(Shipped, "gate");
    }

    public void Dispose() => Directory.Delete(dir, recursive: true);

    static FileStream Hold(string file, FileShare share = FileShare.None) => new(file, FileMode.Open, FileAccess.Read, share);

    static void HasItsFiles(string copy)
    {
        Assert.All(HostLauncher.Files, file => Assert.True(File.Exists(Path.Combine(copy, file))));
        // Only the gate is in the folder that goes into PATH, and nothing half-made is left.
        Assert.Equal(HostLauncher.Files.Length, Directory.GetFiles(copy).Length);
        if (Directory.Exists(Path.GetDirectoryName(Gate(copy)))) Assert.True(Directory.GetFiles(Path.GetDirectoryName(Gate(copy))!).Length <= 1);
    }

    [Fact]
    public void Its_name_follows_the_files_a_host_needs_and_not_the_gate()
    {
        var copy = HostLauncher.EnsureCopy(Source, Root);
        HasItsFiles(copy);
        Assert.Equal("gate", File.ReadAllText(Gate(copy)));

        // Another gate, one that cannot be read, or none (an older package): the same host, and the gate it has stays or is replaced.
        File.WriteAllText(Shipped, "newer");
        Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        Assert.Equal("newer", File.ReadAllText(Gate(copy)));
        using (Hold(Shipped)) Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        File.Delete(Shipped);
        Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        Assert.Equal("newer", File.ReadAllText(Gate(copy)));
        HasItsFiles(copy);

        File.WriteAllText(Path.Combine(Source, "conpty.dll"), "2");
        Assert.NotEqual(copy, HostLauncher.EnsureCopy(Source, Root));
    }

    [Theory]
    [InlineData("unreadable")]
    [InlineData("not copied")]
    public void A_start_that_had_to_do_without_the_gate_is_made_good_by_the_next(string how)
    {
        string copy;
        if (how == "unreadable")
        {
            using (Hold(Shipped)) copy = HostLauncher.EnsureCopy(Source, Root);
        }
        else
        {
            // Something stands where the gate's folder belongs.
            copy = HostLauncher.EnsureCopy(Source, Root);
            Directory.Delete(Path.GetDirectoryName(Gate(copy))!, true);
            File.WriteAllText(Path.GetDirectoryName(Gate(copy))!, "");
            Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
            File.Delete(Path.GetDirectoryName(Gate(copy))!);
        }
        HasItsFiles(copy);
        Assert.False(File.Exists(Gate(copy)));

        // The host runs from it by then, or has ended: its own file is not touched either way.
        using (Hold(Path.Combine(copy, HostLauncher.Exe), FileShare.Read)) Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        Assert.Equal("gate", File.ReadAllText(Gate(copy)));
        File.Delete(Gate(copy));
        Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        Assert.Equal("gate", File.ReadAllText(Gate(copy)));
        HasItsFiles(copy);
    }

    [Fact]
    public void A_gate_in_use_stays_until_it_can_be_replaced()
    {
        var copy = HostLauncher.EnsureCopy(Source, Root);
        File.WriteAllText(Shipped, "newer");
        using (Hold(Gate(copy), FileShare.Read)) Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
        Assert.Equal("gate", File.ReadAllText(Gate(copy)));
        HasItsFiles(copy);
        HostLauncher.EnsureCopy(Source, Root);
        Assert.Equal("newer", File.ReadAllText(Gate(copy)));
    }

    /// <summary>An update while a client still has the page gate open, then back to that build.</summary>
    [Fact]
    public void A_copy_pruned_but_for_its_gate_is_made_whole_again()
    {
        var copy = HostLauncher.EnsureCopy(Source, Root);
        using (Hold(Gate(copy), FileShare.Read))
        {
            Assert.Equal(0, HostLauncher.PruneCopies(Root, "shell-rust-bbbbbbbbbbbb"));
            Assert.True(File.Exists(Gate(copy)));
            Assert.False(File.Exists(Path.Combine(copy, HostLauncher.Exe)));
            Assert.Equal(copy, HostLauncher.EnsureCopy(Source, Root));
            HasItsFiles(copy);
        }
        Assert.Single(Directory.GetDirectories(Root));
        Assert.Equal(1, HostLauncher.PruneCopies(Root, "shell-rust-bbbbbbbbbbbb"));
        Assert.False(Directory.Exists(copy));
    }

    /// <summary>A shell that finds a host running: of its own build, it goes on and gets its gate; of an older one it is not
    /// taken for the current one because the gate cannot be read.</summary>
    [Fact]
    public async Task A_running_host_is_told_by_the_files_it_needs()
    {
        // Any program that waits: cmd.exe under the host's name.
        File.Copy(Path.Combine(Environment.SystemDirectory, "cmd.exe"), Path.Combine(Source, HostLauncher.Exe), overwrite: true);
        string copy;
        using (Hold(Shipped)) copy = HostLauncher.EnsureCopy(Source, Root);
        using var host = Process.Start(new ProcessStartInfo(Path.Combine(copy, HostLauncher.Exe), "/d /q /k echo ready")
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true, RedirectStandardOutput = true,
        })!;
        try
        {
            Assert.Equal("ready", await host.StandardOutput.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(30)));
            var launcher = new HostLauncher(Source, "test");
            using (Hold(Shipped)) Assert.True(launcher.RunsCurrentBuild(host.Id));
            Assert.False(File.Exists(Gate(copy)));
            Assert.True(launcher.RunsCurrentBuild(host.Id));
            Assert.Equal("gate", File.ReadAllText(Gate(copy)));

            File.WriteAllText(Path.Combine(Source, "conpty.dll"), "2");
            File.WriteAllText(Shipped, "newer");
            Assert.False(launcher.RunsCurrentBuild(host.Id));
            using (Hold(Shipped)) Assert.False(launcher.RunsCurrentBuild(host.Id));
            // The older host keeps the gate of its own build.
            Assert.Equal("gate", File.ReadAllText(Gate(copy)));
            // A file the new host needs that cannot be read: unknown, so nothing is started on a guess.
            using (Hold(Path.Combine(Source, "conpty.dll"))) Assert.True(launcher.RunsCurrentBuild(host.Id));
        }
        finally
        {
            host.Kill(entireProcessTree: true);
            await host.WaitForExitAsync();
        }
    }
}
