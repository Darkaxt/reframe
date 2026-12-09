using System.Runtime.InteropServices;
using Reframe.Shell;
using Xunit;

namespace Reframe.Shell.Tests;

public class RuntimeEventsTests
{
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();

    [Fact]
    public void Finds_the_method_whose_code_holds_an_address()
    {
        var table = new RuntimeEvents.MethodTable();
        table.Add(0x3000, 0x100, "C.Third");
        table.Add(0x1000, 0x80, "A.First");
        table.Add(0x2000, 0x40, "B.Second");
        Assert.Equal("A.First", table.Find(0x1000));
        Assert.Equal("A.First", table.Find(0x107f));
        Assert.Null(table.Find(0x1080));
        Assert.Equal("B.Second", table.Find(0x2010));
        Assert.Equal("C.Third", table.Find(0x30ff));
        Assert.Null(table.Find(0xfff));
        Assert.Null(table.Find(0x3100));
    }

    [Fact]
    public void Tells_which_thread_holds_the_lock_a_thread_waits_for()
    {
        using var events = new RuntimeEvents();
        var gate = new object();
        using var held = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        uint owner = 0, waiter = 0;
        var holder = new Thread(() =>
        {
            owner = GetCurrentThreadId();
            lock (gate)
            {
                held.Set();
                release.Wait(TimeSpan.FromSeconds(30));
            }
        }) { IsBackground = true };
        var blocked = new Thread(() =>
        {
            waiter = GetCurrentThreadId();
            lock (gate) { }
        }) { IsBackground = true };
        holder.Start();
        held.Wait(TimeSpan.FromSeconds(10));
        blocked.Start();
        try
        {
            // The listener hears of the contention shortly after it starts.
            (TimeSpan For, ulong Owner)? wait = null;
            for (var i = 0; i < 100 && wait is null; i++)
            {
                Thread.Sleep(100);
                if (waiter != 0) wait = events.WaitingOn(waiter);
            }
            Assert.NotNull(wait);
            Assert.Equal(owner, (uint)wait.Value.Owner);
        }
        finally
        {
            release.Set();
            holder.Join();
            blocked.Join();
        }
        // Once the lock is taken the wait is over.
        for (var i = 0; i < 50 && events.WaitingOn(waiter) is not null; i++) Thread.Sleep(100);
        Assert.Null(events.WaitingOn(waiter));
    }

    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    static void WaitsInAMethodCompiledLate(ManualResetEvent release) => release.WaitOne();

    [Fact]
    public void Names_a_stack_frame_in_a_method_compiled_after_it_started()
    {
        using var events = new RuntimeEvents();
        using var release = new ManualResetEvent(false);
        uint id = 0;
        // Compiled at its first call, after the listener started (the tests are not precompiled).
        var thread = new Thread(() =>
        {
            id = GetCurrentThreadId();
            WaitsInAMethodCompiledLate(release);
        }) { IsBackground = true };
        thread.Start();
        try
        {
            string stack = "";
            for (var i = 0; i < 50 && !stack.Contains(nameof(WaitsInAMethodCompiledLate)); i++)
            {
                Thread.Sleep(100);
                stack = string.Join(" <- ", NativeStacks.Read(method: events.MethodAt).FirstOrDefault(t => t.Thread == id).Frames ?? []);
            }
            Assert.Contains($"{typeof(RuntimeEventsTests).FullName}.{nameof(WaitsInAMethodCompiledLate)} (jit 0x", stack);
        }
        finally
        {
            release.Set();
            thread.Join();
        }
    }
}
