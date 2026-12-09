using System.Collections.Concurrent;
using System.Diagnostics;
using System.Diagnostics.Tracing;

namespace Reframe.Shell;

/// <summary>
/// What the .NET runtime tells this process about itself, for the stall logs (<see cref="UiWatchdog"/>), read through
/// an in-process listener (nothing attaches to the process, nothing is suspended or copied):
/// <list type="bullet">
/// <item>where each method compiled from now on lives (the JIT's method-load events), so a stall's "jit 0x…" frames are
/// named by type and method (<see cref="MethodAt"/>);</item>
/// <item>which thread holds a lock another thread waits for (lock contention events, which name the owner since .NET 8),
/// so a UI thread stuck on a lock logs who holds it (<see cref="WaitingOn"/>), and a UI wait for a lock of 400 ms or
/// more is logged when it ends.</item>
/// </list>
/// It costs an event per method compiled (most of the shell is precompiled) and per contended lock, and the table of
/// compiled methods (a name and an address range each).
/// </summary>
public sealed class RuntimeEvents : EventListener
{
    const EventKeywords JitKeyword = (EventKeywords)0x10;
    const EventKeywords ContentionKeyword = (EventKeywords)0x4000;
    const long LogLockWaitFromMs = 400;

    public static RuntimeEvents? Instance { get; private set; }

    /// <summary>The UI thread (OS id), whose lock waits are logged; 0 before it is known.</summary>
    public static uint UiThread;

    readonly MethodTable methods = new();
    readonly ConcurrentDictionary<long, (long Since, ulong Owner)> waits = new();

    public static void Start()
    {
        try
        {
            Instance ??= new RuntimeEvents();
        }
        catch (Exception e)
        {
            Trace.WriteLine($"runtime events: not listening ({e.GetType().Name}: {e.Message})");
        }
    }

    protected override void OnEventSourceCreated(EventSource source)
    {
        if (source.Name == "Microsoft-Windows-DotNETRuntime")
            EnableEvents(source, EventLevel.Verbose, JitKeyword | ContentionKeyword);
    }

    protected override void OnEventWritten(EventWrittenEventArgs e)
    {
        try
        {
            var name = e.EventName ?? "";
            if (name.StartsWith("MethodLoadVerbose", StringComparison.Ordinal))
            {
                if (Field(e, "MethodStartAddress") is { } start && Field(e, "MethodSize") is { } size && size > 0)
                    methods.Add(start, (uint)size, $"{Text(e, "MethodNamespace")}.{Text(e, "MethodName")}");
            }
            else if (name.StartsWith("ContentionStart", StringComparison.Ordinal))
                waits[e.OSThreadId] = (Stopwatch.GetTimestamp(), Field(e, "LockOwnerThreadID") ?? 0);
            else if (name.StartsWith("ContentionStop", StringComparison.Ordinal))
            {
                if (!waits.TryRemove(e.OSThreadId, out var wait) || e.OSThreadId != UiThread || UiThread == 0) return;
                var ms = (long)Stopwatch.GetElapsedTime(wait.Since).TotalMilliseconds;
                if (ms >= LogLockWaitFromMs)
                    Trace.WriteLine($"ui: the UI thread waited {ms} ms for a lock{(wait.Owner != 0 ? $" held by thread {wait.Owner}" : "")}");
            }
        }
        catch (Exception)
        {
            // a payload of another shape: not worth failing the listener for
        }
    }

    static ulong? Field(EventWrittenEventArgs e, string field)
    {
        var at = e.PayloadNames?.IndexOf(field) ?? -1;
        return at >= 0 && e.Payload?[at] is { } value ? Convert.ToUInt64(value) : null;
    }

    static string Text(EventWrittenEventArgs e, string field)
    {
        var at = e.PayloadNames?.IndexOf(field) ?? -1;
        return at >= 0 ? e.Payload?[at] as string ?? "?" : "?";
    }

    /// <summary>The compiled method whose code holds the address ("Namespace.Type.Method"), or null.</summary>
    public string? MethodAt(ulong address) => methods.Find(address);

    /// <summary>When the thread waits for a lock: since how long, and the thread that holds it (0 when not known).</summary>
    public (TimeSpan For, ulong Owner)? WaitingOn(uint thread) =>
        waits.TryGetValue(thread, out var wait) ? (Stopwatch.GetElapsedTime(wait.Since), wait.Owner) : null;

    /// <summary>Address ranges of compiled code and their methods. Added to as methods compile; searched only when a
    /// stall is logged, so it is kept unsorted until then.</summary>
    public sealed class MethodTable
    {
        readonly List<(ulong Start, uint Size, string Name)> entries = [];
        bool sorted = true;

        public void Add(ulong start, uint size, string name)
        {
            lock (entries)
            {
                if (entries.Count > 0 && entries[^1].Start > start) sorted = false;
                entries.Add((start, size, name));
            }
        }

        public string? Find(ulong address)
        {
            lock (entries)
            {
                if (!sorted)
                {
                    entries.Sort((a, b) => a.Start.CompareTo(b.Start));
                    sorted = true;
                }
                // The last range starting at or before the address (code freed and reused: the newest one, by order of
                // start; ties are rare enough to take the first found).
                int low = 0, high = entries.Count - 1, found = -1;
                while (low <= high)
                {
                    var mid = (low + high) / 2;
                    if (entries[mid].Start <= address) { found = mid; low = mid + 1; }
                    else high = mid - 1;
                }
                if (found < 0) return null;
                var (start, size, name) = entries[found];
                return address < start + size ? name : null;
            }
        }
    }
}
