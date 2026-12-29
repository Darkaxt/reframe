using System.Net.Http;
using System.Text;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What a thread keeps running: its names, and the host's lists.</summary>
public class RunningWorkTests
{
    [Theory]
    [InlineData("npm test", "npm test")]
    [InlineData("WATCHDOG_ID=42907bac sh -c 'npm run e2e'", "npm run e2e")]
    [InlineData("WATCHDOG_ID=17903596 true; cd E:/work; mkdir -p logs/r1; export A=\"b c\"; ./build.sh all > logs/r1/out.txt 2>&1", "./build.sh all > logs/r1/out.txt 2>&1")]
    [InlineData("cd \"/c/my work\" && python -m pytest tests -q", "python -m pytest tests -q")]
    [InlineData("# don't stop; it's long\nset -e\nnpm run build\nnpm test", "npm run build")]
    [InlineData("A=1;B=$(date +%s) make all", "make all")]
    [InlineData("p=\"\"; while :; do sleep 5; done", "while :; do sleep 5; done")]
    [InlineData("WATCHDOG_ID=1 bash -lc \"cd /e/x && echo \\\"a; b\\\" && make\"", "echo \"a; b\" && make")]
    [InlineData("bash scripts/ci-watch.sh 12", "bash scripts/ci-watch.sh 12")]
    [InlineData("& \"C:\\Program Files\\Git\\bin\\bash.exe\" -lc \"bash r4.sh one\"", "bash r4.sh one")]
    [InlineData("$ErrorActionPreference = 'Stop'\n$env:TASK = \"a b\"; dotnet test", "dotnet test")]
    [InlineData("$run = gh run view 5 --json status", "$run = gh run view 5 --json status")]
    [InlineData("cmd.exe /c build.cmd release", "build.cmd release")]
    [InlineData("\"$LOCALAPPDATA/bin/client.exe\" gate exec --tool pipeline --owner-task \"Run the unit tests\" -- python -m pytest", "Run the unit tests")]
    [InlineData("for t in a b; do client gate exec --owner-task \"$t\" -- x; done", "for t in a b; do client gate exec --owner-task \"$t\" -- x; done")]
    [InlineData("cd /c/work", "cd /c/work")]
    [InlineData("X=1", "X=1")]
    [InlineData("   ", "a shell command")]
    [InlineData("echo 'not closed; cd x", "echo 'not closed; cd x")]
    public void ACommandIsNamedWithoutWhatOnlyLaunchesIt(string command, string name) => Assert.Equal(name, RunningName.OfCommand(command));

    [Fact]
    public void TheThreadsOwnDescriptionIsTheName()
    {
        Assert.Equal("Run all tests", RunningName.Of(RunningKind.Shell, " Run all\ttests\n", "cd x && npm test"));
        // The client gives the command as the description when the thread gave none, shortened when it is long.
        Assert.Equal("npm test", RunningName.Of(RunningKind.Shell, "cd x && npm test", "cd x && npm test"));
        var command = "cd x && npm test " + new string('a', 1200);
        Assert.StartsWith("npm test aaa", RunningName.Of(RunningKind.Shell, command[..1000] + "… [+217 chars]", command));
        Assert.Equal("reframe/request_audit", RunningName.Of(RunningKind.Other, "reframe/request_audit", null));
        Assert.Equal("Look at the design", RunningName.Of(RunningKind.Agent, null, "Look at the design\nand say"));
        Assert.Equal(200, RunningName.Of(RunningKind.Shell, new string('b', 500), "x").Length);
    }

    static JsonObject Told(string work) => new() { ["sessionId"] = "s1", ["work"] = JsonNode.Parse(work) };

    [Fact]
    public void AListIsReadAsTheHostGivesIt()
    {
        var (id, work) = RunningWork.Parse(Told("""
            [{ "id": "b1", "kind": "shell", "description": null, "command": "WATCHDOG_ID=1 sh -c 'npm test'", "since": 1798538400000, "until": null, "output": "C:/t/b1.output" },
             { "id": "b2", "kind": "monitor", "description": "Errors", "command": "tail -f log", "since": 1798538460000, "until": 1798540260000, "output": null },
             { "id": "k3", "kind": "something new", "since": 1798538470000 }, { "kind": "shell" }, 7]
            """))!.Value;
        Assert.Equal("s1", id);
        var start = DateTimeOffset.FromUnixTimeMilliseconds(1798538400000);
        Assert.Equal([
            new RunningWork("b1", RunningKind.Shell, "npm test", "WATCHDOG_ID=1 sh -c 'npm test'", start, null, "C:/t/b1.output"),
            new RunningWork("b2", RunningKind.Monitor, "Errors", "tail -f log", start.AddMinutes(1), start.AddMinutes(31), null),
            new RunningWork("k3", RunningKind.Other, "background work", null, start.AddSeconds(70), null, null),
        ], work);
        Assert.Equal("npm test (+2 more)", RunningWork.Label(work));
        // An empty list says that nothing runs; anything else says nothing.
        Assert.Empty(RunningWork.Parse(Told("[]"))!.Value.Work);
        Assert.Null(RunningWork.Parse(new JsonObject { ["sessionId"] = "s1" }));
        Assert.Null(RunningWork.Parse(null));
    }

    [Fact]
    public async Task AnOlderHostIsNotAskedAndTellsNothing()
    {
        await using var host = new FakeHost();
        var attached = await ShellAttach.AttachAsync(host.ProfileDir, takeOver: false);
        await using var connection = attached.Connection!;
        Assert.Empty(await new HostServices(connection).RunningAsync());
        Assert.DoesNotContain(host.Requests, r => (string?)r["service"] == "running");
        attached.Lock?.Dispose();
    }

    /// <summary>From the real host (see HostStartTests): a thread's hooks and transcript come out as its list and its changes.</summary>
    public static async Task FollowsAThreadAsync(HostConnection connection, string folder)
    {
        var services = new HostServices(connection);
        var told = System.Threading.Channels.Channel.CreateUnbounded<IReadOnlyList<RunningWork>>();
        services.RunningChanged += (id, work) => { if (id == "t1") told.Writer.TryWrite(work); };
        async Task<IReadOnlyList<RunningWork>> Next() => await told.Reader.ReadAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(30));
        var file = Path.Combine(folder, "conversation.jsonl");
        using var http = new HttpClient();
        async Task Hook(string name, JsonObject payload)
        {
            payload["transcript_path"] = file;
            using var request = new HttpRequestMessage(HttpMethod.Post, $"http://127.0.0.1:{connection.Welcome.Hooks!.Port}/hook/t1/{name}") { Content = new StringContent(payload.ToJsonString(), Encoding.UTF8, "application/json") };
            request.Headers.Add("X-Reframe-Token", connection.Welcome.Hooks!.Token);
            (await http.SendAsync(request)).EnsureSuccessStatusCode();
        }
        void Write(string line) => File.AppendAllText(file, line.Replace("NOW", DateTime.UtcNow.ToString("yyyy-MM-ddTHH:mm:ss.fffZ")) + "\n");

        await Hook("SessionStart", new JsonObject { ["source"] = "startup" });
        Assert.Empty(await Next());
        Write("""{"type":"assistant","timestamp":"NOW","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"cd x && npm test","run_in_background":true}}]}}""");
        Write("""{"type":"user","timestamp":"NOW","toolUseResult":{"backgroundTaskId":"b1","backgroundOutputPath":"C:/t/b1.output"},"message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"x"}]}}""");
        await Hook("PostToolUse", new JsonObject { ["tool_name"] = "Bash", ["tool_use_id"] = "c1" });
        var work = Assert.Single(await Next());
        Assert.Equal(("b1", RunningKind.Shell, "npm test", "C:/t/b1.output"), (work.Id, work.Kind, work.Name, work.OutputPath));
        // A window that comes later gets the same.
        var (listed, same) = Assert.Single(await services.RunningAsync());
        Assert.Equal(("t1", work), (listed, Assert.Single(same)));
        await Hook("Stop", new JsonObject { ["background_tasks"] = new JsonArray() });
        Assert.Empty(await Next());
    }
}
