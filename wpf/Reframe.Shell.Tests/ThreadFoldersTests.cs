using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ThreadFoldersTests
{
    [Fact]
    public void Names_the_project_as_Claude_Code_does()
    {
        Assert.Equal("C--Users-darka-Documents-Projects-Android", ThreadFolders.ProjectName(@"C:\Users\darka\Documents\Projects\Android"));
        Assert.Equal("D--Downloads-Public", ThreadFolders.ProjectName(@"D:\Downloads\Public"));
        Assert.Equal("D--My-App-v1-2", ThreadFolders.ProjectName(@"D:\My App\v1.2"));
    }

    [Fact]
    public void Compares_folders_ignoring_case_slashes_and_a_trailing_separator()
    {
        Assert.True(ThreadFolders.SameFolder(@"D:\Projects\App\", "d:/projects/app"));
        Assert.False(ThreadFolders.SameFolder(@"D:\Projects\App", @"D:\Projects\App2"));
        Assert.False(ThreadFolders.SameFolder(null, @"D:\a"));
    }

    [Fact]
    public void Reads_only_the_trust_of_the_folder_from_claude_json()
    {
        const string json = """{"projects":{"C:/Work/Trusted":{"hasTrustDialogAccepted":true},"C:/Work/Asked":{"hasTrustDialogAccepted":false}}}""";
        Assert.True(ThreadFolders.ClaudeTrusts(json, @"C:\Work\Trusted"));
        Assert.False(ThreadFolders.ClaudeTrusts(json, @"C:\Work\Asked"));
        Assert.False(ThreadFolders.ClaudeTrusts(json, @"C:\Work\Other"));
        Assert.False(ThreadFolders.ClaudeTrusts("not json", @"C:\Work\Trusted"));
        Assert.False(ThreadFolders.ClaudeTrusts(null, @"C:\Work\Trusted"));
    }

    [Fact]
    public void Finds_claude_json_beside_the_home()
    {
        Assert.Equal(@"C:\Users\u\.claude.json", ThreadFolders.ClaudeJsonPath(@"C:\Users\u\.claude"));
        Assert.Equal(@"D:\cfg\.claude.json", ThreadFolders.ClaudeJsonPath(@"D:\cfg"));
    }

    [Fact]
    public void Trusts_an_existing_folder_a_thread_of_the_same_client_used_or_Claude_Code_trusts()
    {
        var root = Directory.CreateTempSubdirectory("reframe-folders-").FullName;
        try
        {
            var used = Directory.CreateDirectory(Path.Combine(root, "used")).FullName;
            var trusted = Directory.CreateDirectory(Path.Combine(root, "trusted")).FullName;
            var fresh = Directory.CreateDirectory(Path.Combine(root, "fresh")).FullName;
            var threads = new[] { new SessionRecord { Id = "a", Cwd = used, Launch = new LaunchOptions { Provider = "anthropic" } } };
            var json = """{"projects":{"FOLDER":{"hasTrustDialogAccepted":true}}}""".Replace("FOLDER", trusted.Replace('\\', '/'));
            Assert.True(ThreadFolders.Trusted("chatgpt", used, threads, null));
            Assert.True(ThreadFolders.Trusted("anthropic", trusted, threads, json));
            Assert.False(ThreadFolders.Trusted("anthropic", fresh, threads, json));
            // agy keeps a trust of its own: a Claude thread's folder is not one.
            Assert.False(ThreadFolders.Trusted("gemini", used, threads, json));
            Assert.False(ThreadFolders.Trusted("anthropic", Path.Combine(root, "missing"), threads, json));
            Assert.False(ThreadFolders.Trusted("anthropic", "relative", threads, json));
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    [Fact]
    public void Moves_the_transcript_and_its_session_folder_to_the_folders_project()
    {
        var home = Directory.CreateTempSubdirectory("reframe-folders-home-").FullName;
        try
        {
            const string id = "11111111-2222-3333-4444-555555555555";
            var from = Directory.CreateDirectory(Path.Combine(home, "projects", "D--Old")).FullName;
            File.WriteAllText(Path.Combine(from, id + ".jsonl"), "{}\n");
            Directory.CreateDirectory(Path.Combine(from, id, "history"));
            File.WriteAllText(Path.Combine(from, id, "history", "history.jsonl"), "{}\n");
            File.WriteAllText(Path.Combine(from, "other.jsonl"), "{}\n");

            Assert.Null(ThreadFolders.MoveConversation(home, id, @"C:\New\Place"));

            var to = Path.Combine(home, "projects", "C--New-Place");
            Assert.True(File.Exists(Path.Combine(to, id + ".jsonl")));
            Assert.True(File.Exists(Path.Combine(to, id, "history", "history.jsonl")));
            Assert.False(File.Exists(Path.Combine(from, id + ".jsonl")));
            Assert.False(Directory.Exists(Path.Combine(from, id)));
            Assert.True(File.Exists(Path.Combine(from, "other.jsonl")));
            Assert.Equal(Path.Combine(to, id + ".jsonl"), ClaudeRegistry.TranscriptFile(home, id));
            // Already there: nothing to do.
            Assert.Null(ThreadFolders.MoveConversation(home, id, @"C:\New\Place"));
            Assert.NotNull(ThreadFolders.MoveConversation(home, "22222222-2222-3333-4444-555555555555", @"C:\New\Place"));
            Assert.NotNull(ThreadFolders.MoveConversation(home, "..", @"C:\New\Place"));
        }
        finally
        {
            Directory.Delete(home, recursive: true);
        }
    }

    [Fact]
    public void Does_not_overwrite_a_conversation_already_in_the_target_project()
    {
        var home = Directory.CreateTempSubdirectory("reframe-folders-home-").FullName;
        try
        {
            const string id = "11111111-2222-3333-4444-555555555555";
            var from = Directory.CreateDirectory(Path.Combine(home, "projects", "D--Old")).FullName;
            File.WriteAllText(Path.Combine(from, id + ".jsonl"), "old\n");
            var to = Directory.CreateDirectory(Path.Combine(home, "projects", "C--New")).FullName;
            Directory.CreateDirectory(Path.Combine(to, id));

            Assert.NotNull(ThreadFolders.MoveConversation(home, id, @"C:\New"));
            Assert.Equal("old\n", File.ReadAllText(Path.Combine(from, id + ".jsonl")));
        }
        finally
        {
            Directory.Delete(home, recursive: true);
        }
    }
}
