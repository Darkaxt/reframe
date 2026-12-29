using System.Diagnostics;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Host start, hot swap and the single instance (stage 4, S3).</summary>
public class HostStartTests
{
    static readonly TimeSpan Wait = TimeSpan.FromSeconds(10);

    static string NewProfile() => Path.Combine(Path.GetTempPath(), "reframe-shell-tests", Guid.NewGuid().ToString("N"));

    [Fact]
    public async Task Starts_a_host_when_none_runs_and_attaches_as_the_primary()
    {
        var profile = NewProfile();
        FakeHost? started = null;
        var calls = 0;
        HostStarter start = (hostDir, token, _) =>
        {
            calls++;
            Assert.Equal(Path.Combine(profile, "ptyhost"), hostDir);
            Assert.Equal(token, File.ReadAllText(Path.Combine(hostDir, "token")));
            started = new FakeHost(profileDir: profile);
            return Task.FromResult(started.Descriptor);
        };
        try
        {
            var result = await ShellAttach.AttachAsync(profile, takeOver: false, start: start);
            Assert.Equal(AttachOutcome.Attached, result.Outcome);
            Assert.StartsWith("started and attached", result.Message);
            Assert.Equal(1, calls);
            Assert.False(result.Connection!.IsObserver);
            var hello = Assert.Single(started!.Hellos);
            Assert.NotEqual("observer", (string?)hello["role"]);
            Assert.Matches("^[0-9a-f]{64}$", HostFiles.ReadToken(Path.Combine(profile, "ptyhost")));
            await result.Connection.DisposeAsync();
            result.Lock!.Dispose();
            // Leaving never ends the host's sessions.
            Assert.DoesNotContain(started.Requests, r => (string?)r["type"] == "shutdown");
        }
        finally
        {
            if (started is not null) await started.DisposeAsync();
        }
    }

    [Fact]
    public async Task Attaches_to_a_running_host_of_an_older_release_instead_of_starting_one()
    {
        await using var host = new FakeHost(launch: true);
        var result = await ShellAttach.AttachAsync(host.ProfileDir, takeOver: false,
            start: (_, _, _) => throw new InvalidOperationException("started a second host"));
        Assert.Equal(AttachOutcome.Attached, result.Outcome);
        Assert.StartsWith("attached to", result.Message);
        await result.Connection!.DisposeAsync();
        result.Lock!.Dispose();
    }

    [Fact]
    public async Task An_inaccessible_descriptor_pid_does_not_prevent_an_authenticated_attach()
    {
        // PID 0 is Windows' Idle process: opening it to check HasExited is denied, even to administrators.
        // A saved host PID may likewise have been reused by a protected process. Discovery must not crash or
        // declare an inaccessible host dead; its authenticated pipe handshake decides whether it is usable.
        await using var host = new FakeHost(launch: true, pid: 0);
        var result = await ShellAttach.AttachAsync(host.ProfileDir, takeOver: false,
            start: (_, _, _) => throw new InvalidOperationException("started a second host"));
        try
        {
            Assert.True(result.Outcome == AttachOutcome.Attached, result.Message);
            Assert.True(result.Connection!.CanStartSessions);
            Assert.Equal("s1", Assert.Single(result.Connection.Welcome.Sessions).SessionId);
            Assert.DoesNotContain(host.Requests, r => (string?)r["type"] is "shutdown" or "dispose");
        }
        finally
        {
            if (result.Connection is { } connection) await connection.DisposeAsync();
            result.Lock?.Dispose();
        }
    }

    [Fact]
    public async Task An_absent_descriptor_pid_is_still_ignored()
    {
        await using var host = new FakeHost(launch: true, pid: -1);
        Assert.Empty(HostFiles.ReadDescriptors(HostFiles.HostDir(host.ProfileDir)));
    }

    [Fact]
    public async Task A_host_of_another_build_keeps_its_sessions_beside_a_current_one_started_for_new_ones()
    {
        // Same release line, but its files differ from the ones this shell ships (a Rust-side change): it can start
        // sessions, yet the thread tools it hands them would be the old build's.
        await using var stale = new FakeHost(launch: true, session: true);
        FakeHost? started = null;
        try
        {
            var result = await ShellAttach.AttachAsync(stale.ProfileDir, takeOver: false, isAlive: _ => true,
                isCurrent: pid => pid != stale.Descriptor.Pid, start: (_, _, _) =>
                {
                    started = new FakeHost(profileDir: stale.ProfileDir, launch: true, session: false, pid: 1);
                    return Task.FromResult(started.Descriptor);
                });
            Assert.True(result.Outcome == AttachOutcome.Attached, result.Message);
            Assert.StartsWith("started and attached", result.Message);
            Assert.Empty(result.Connection!.Welcome.Sessions);
            var older = Assert.Single(result.Older!);
            Assert.Equal("s1", Assert.Single(older.Welcome.Sessions).SessionId);
            await older.DisposeAsync();
            await result.Connection.DisposeAsync();
            result.Lock!.Dispose();
        }
        finally
        {
            if (started is not null) await started.DisposeAsync();
        }
    }

    [Fact]
    public async Task A_host_of_another_build_is_still_used_when_no_current_one_can_be_started()
    {
        await using var stale = new FakeHost(launch: true);
        var result = await ShellAttach.AttachAsync(stale.ProfileDir, takeOver: false, isCurrent: _ => false,
            start: (_, _, _) => throw new IOException("no host files"));
        Assert.Equal(AttachOutcome.Attached, result.Outcome);
        Assert.True(result.Connection!.CanStartSessions);
        await result.Connection.DisposeAsync();
        result.Lock!.Dispose();
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_host_that_cannot_start_sessions_keeps_its_own_beside_a_started_one(bool running)
    {
        // A host from before launch.spawnPlan (an earlier release's, kept running across the update).
        await using var old = new FakeHost(session: running);
        FakeHost? started = null;
        try
        {
            var result = await ShellAttach.AttachAsync(old.ProfileDir, takeOver: false, isAlive: _ => true, start: (_, _, _) =>
            {
                started = new FakeHost(profileDir: old.ProfileDir, launch: true, session: false, pid: 1);
                return Task.FromResult(started.Descriptor);
            });
            Assert.True(result.Outcome == AttachOutcome.Attached, result.Message);
            Assert.StartsWith("started and attached", result.Message);
            Assert.True(result.Connection!.CanStartSessions);
            Assert.Empty(result.Connection.Welcome.Sessions);
            if (running)
            {
                // Its sessions stay where they run: attached, never ended.
                var older = Assert.Single(result.Older!);
                Assert.True(older.IsOpen);
                Assert.Equal("s1", Assert.Single(older.Welcome.Sessions).SessionId);
                Assert.Contains("keeps its 1 sessions", result.Message);
                await older.DisposeAsync();
            }
            else Assert.Empty(result.Older!);
            Assert.DoesNotContain(old.Requests, r => (string?)r["type"] is "shutdown" or "dispose");
            await result.Connection.DisposeAsync();
            result.Lock!.Dispose();
        }
        finally
        {
            if (started is not null) await started.DisposeAsync();
        }
    }

    [Fact]
    public async Task Starts_no_host_while_reframe_holds_the_profile()
    {
        var profile = NewProfile();
        Directory.CreateDirectory(profile);
        try
        {
            using (new FileStream(Path.Combine(profile, "lockfile"), FileMode.Create, FileAccess.Write, FileShare.Read))
            {
                var result = await ShellAttach.AttachAsync(profile, takeOver: false,
                    start: (_, _, _) => throw new InvalidOperationException("started a host beside reframe"));
                Assert.Equal(AttachOutcome.NoHost, result.Outcome);
                Assert.Contains("Electron", result.Message);
            }
            Assert.False(File.Exists(Path.Combine(profile, "ptyhost", "token")));
        }
        finally
        {
            Directory.Delete(profile, true);
        }
    }

    [Fact]
    public async Task A_failed_start_is_reported_and_frees_the_lock()
    {
        var profile = NewProfile();
        var result = await ShellAttach.AttachAsync(profile, false, start: (_, _, _) => throw new TimeoutException("the pty host did not start in time"));
        Assert.Equal(AttachOutcome.Failed, result.Outcome);
        Assert.Contains("did not start", result.Message);
        using var shellLock = Presence.AcquireShellLock(profile);
        Assert.NotNull(shellLock);
    }

    [Fact]
    public void The_token_is_made_once_and_kept()
    {
        var dir = Path.Combine(NewProfile(), "ptyhost");
        var token = HostFiles.EnsureToken(dir);
        Assert.Matches("^[0-9a-f]{64}$", token);
        Assert.Equal(token, HostFiles.EnsureToken(dir));
        Assert.Equal(token, HostFiles.ReadToken(dir));
        var rules = new FileInfo(Path.Combine(dir, "token")).GetAccessControl()
            .GetAccessRules(true, true, typeof(System.Security.Principal.SecurityIdentifier));
        var rule = Assert.Single(rules.Cast<System.Security.AccessControl.FileSystemAccessRule>());
        Assert.Equal(System.Security.Principal.WindowsIdentity.GetCurrent().User, rule.IdentityReference);
        Assert.False(rule.IsInherited);
    }

    [Fact]
    public async Task A_second_launch_activates_the_first()
    {
        var profile = NewProfile();
        var activated = new TaskCompletionSource();
        using (var first = SingleInstance.TryAcquire(profile, () => activated.TrySetResult()))
        {
            Assert.NotNull(first);
            Assert.Null(SingleInstance.TryAcquire(profile, () => { }));
            // Another spelling of the same folder is the same profile.
            Assert.Null(SingleInstance.TryAcquire(profile.ToUpperInvariant() + "\\", () => { }));
            using (var other = SingleInstance.TryAcquire(NewProfile(), () => { })) Assert.NotNull(other);
            Assert.True(await SingleInstance.ActivateFirstAsync(profile, Wait));
            await activated.Task.WaitAsync(Wait);
        }
        Assert.False(await SingleInstance.ActivateFirstAsync(profile, TimeSpan.FromMilliseconds(300)));
        using var again = SingleInstance.TryAcquire(profile, () => { });
        Assert.NotNull(again);
    }

    /// <summary>The real Rust host (CI sets REFRAME_RUST_HOST_DIR to the reframe-host artifact): start, welcome, primary.</summary>
    [Fact]
    public async Task Starts_the_rust_host_and_attaches_as_the_primary()
    {
        if (HostLauncher.FindSource(Environment.GetEnvironmentVariable("REFRAME_RUST_HOST_DIR"), AppContext.BaseDirectory) is not { } source)
            return; // no host artifact here
        var profile = NewProfile();
        var launcher = new HostLauncher(source, "shell-test");
        var result = await ShellAttach.AttachAsync(profile, takeOver: false, start: launcher.StartAsync);
        var pid = result.Connection?.Welcome.Pid;
        try
        {
            Assert.True(result.Outcome == AttachOutcome.Attached, result.Message);
            Assert.Equal("rust", result.Connection!.Welcome.Kind);
            Assert.False(result.Connection.IsObserver);
            var descriptor = Assert.Single(HostFiles.ReadDescriptors(Path.Combine(profile, "ptyhost")));
            Assert.Equal(pid, descriptor.Pid);
            Assert.True(File.Exists(Path.Combine(profile, "ptyhost", "runtimes", $"shell-rust-{HostLauncher.Hash(source)[..12]}", HostLauncher.Exe)));

            // The page gate comes with it, in a folder of its own.
            Assert.True(File.Exists(Path.Combine(profile, "ptyhost", "runtimes", $"shell-rust-{HostLauncher.Hash(source)[..12]}", "page-gate", "rundll32.exe")));

            await RunningWorkTests.FollowsAThreadAsync(result.Connection, profile);
            await GatedParentTests.IsNotSpokenForByItsParentAsync(result.Connection, profile, Path.Combine(profile, "ptyhost", "runtimes", $"shell-rust-{HostLauncher.Hash(source)[..12]}"));

            // A later client (here a take-over) finds the running host: no second host is started.
            var again = await ShellAttach.AttachAsync(profile, takeOver: true,
                start: (_, _, _) => throw new InvalidOperationException("started a second host"));
            Assert.True(again.Outcome == AttachOutcome.Attached, again.Message);
            Assert.False(again.Connection!.IsObserver);
            Assert.Equal(pid, again.Connection.Welcome.Pid);
            await again.Connection.DisposeAsync();
            await result.Connection.DisposeAsync();
            result.Lock!.Dispose();
        }
        finally
        {
            if (pid is { } p)
                try { using var process = Process.GetProcessById(p); process.Kill(true); process.WaitForExit(5000); }
                catch (ArgumentException) { }
            try { Directory.Delete(profile, true); } catch (IOException) { } catch (UnauthorizedAccessException) { }
        }
    }

    [Fact]
    public void Unused_host_copies_are_removed_and_copies_in_use_stay()
    {
        var root = NewProfile();
        string Copy(string name)
        {
            var dir = Path.Combine(root, name);
            Directory.CreateDirectory(dir);
            foreach (var file in HostLauncher.Files) File.WriteAllText(Path.Combine(dir, file), name);
            return dir;
        }
        Copy("shell-rust-aaaaaaaaaaaa");
        var old = Copy("shell-rust-bbbbbbbbbbbb");
        var busy = Copy("shell-rust-cccccccccccc");
        var making = Copy($"shell-rust-dddddddddddd.tmp-{Environment.ProcessId}");
        var other = Copy("0.10.1-claudegpt.22-eeeeeeeeeeee");
        // A running host keeps its exe open (without delete sharing).
        using (new FileStream(Path.Combine(busy, HostLauncher.Exe), FileMode.Open, FileAccess.Read, FileShare.Read))
            Assert.Equal(1, HostLauncher.PruneCopies(root, "shell-rust-aaaaaaaaaaaa"));
        Assert.False(Directory.Exists(old));
        Assert.True(File.Exists(Path.Combine(busy, HostLauncher.Exe)) && File.Exists(Path.Combine(busy, "conpty.dll")));
        Assert.True(Directory.Exists(making) && Directory.Exists(other));
        Assert.True(File.Exists(Path.Combine(root, "shell-rust-aaaaaaaaaaaa", HostLauncher.Exe)));
        Directory.Delete(root, true);
    }

    /// <summary>An update while a client still has the page gate open, then back to that build.</summary>
    [Fact]
    public void The_page_gate_is_copied_held_open_and_made_whole_again()
    {
        var (source, root) = (NewProfile(), NewProfile());
        Directory.CreateDirectory(Path.Combine(source, "page-gate"));
        foreach (var file in HostLauncher.Files) File.WriteAllText(Path.Combine(source, file), "1");
        var without = HostLauncher.Hash(source);
        File.WriteAllText(Path.Combine(source, HostLauncher.PageGate), "gate");
        Assert.NotEqual(without, HostLauncher.Hash(source));

        var copy = HostLauncher.EnsureCopy(source, root, "shell-rust-aaaaaaaaaaaa");
        var gate = Path.Combine(copy, HostLauncher.PageGate);
        Assert.Equal("gate", File.ReadAllText(gate));
        using (new FileStream(gate, FileMode.Open, FileAccess.Read, FileShare.Read))
        {
            Assert.Equal(0, HostLauncher.PruneCopies(root, "shell-rust-bbbbbbbbbbbb"));
            Assert.True(File.Exists(gate));
            Assert.False(File.Exists(Path.Combine(copy, HostLauncher.Exe)));
            Assert.Equal(copy, HostLauncher.EnsureCopy(source, root, "shell-rust-aaaaaaaaaaaa"));
            Assert.All(HostLauncher.Files, file => Assert.True(File.Exists(Path.Combine(copy, file))));
        }
        Assert.Single(Directory.GetDirectories(root));
        Assert.Equal(1, HostLauncher.PruneCopies(root, "shell-rust-bbbbbbbbbbbb"));
        Assert.False(Directory.Exists(copy));

        // One that cannot be read (held by another program) is left out: the host starts without it.
        using (new FileStream(Path.Combine(source, HostLauncher.PageGate), FileMode.Open, FileAccess.Read, FileShare.None))
        {
            Assert.Equal(without, HostLauncher.Hash(source));
            var plain = HostLauncher.EnsureCopy(source, root, "shell-rust-dddddddddddd");
            Assert.All(HostLauncher.Files, file => Assert.True(File.Exists(Path.Combine(plain, file))));
            Assert.False(File.Exists(Path.Combine(plain, HostLauncher.PageGate)));
        }
        Assert.NotEqual(without, HostLauncher.Hash(source));

        // An older package without the gate still starts its host.
        File.Delete(Path.Combine(source, HostLauncher.PageGate));
        Assert.NotNull(HostLauncher.FindSource(source, root));
        Assert.False(Directory.Exists(Path.Combine(HostLauncher.EnsureCopy(source, root, "shell-rust-cccccccccccc"), "page-gate")));
        Directory.Delete(source, true);
        Directory.Delete(root, true);
    }
}
