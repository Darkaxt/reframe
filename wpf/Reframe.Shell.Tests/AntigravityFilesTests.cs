using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class AntigravityFilesTests
{
    [Fact]
    public void Deletes_only_the_conversations_own_files()
    {
        var home = Directory.CreateTempSubdirectory("reframe-agy-").FullName;
        try
        {
            const string id = "0c9dd5e1-7e58-4747-ba6d-40895e3db25c", other = "11111111-2222-3333-4444-555555555555";
            void Touch(params string[] parts)
            {
                var path = Path.Combine([home, .. parts]);
                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                File.WriteAllText(path, "x");
            }
            Touch("brain", id, ".system_generated", "logs", "transcript_full.jsonl");
            Touch("brain", id, "scratch", "a.txt");
            Touch("conversations", id + ".db");
            Touch("conversations", id + ".db-wal");
            Touch("annotations", id + ".pbtxt");
            Touch("presence", id + ".lock");
            Touch("brain", other, "x.txt");
            Touch("conversations", other + ".db");
            Touch("history.jsonl");
            Touch("conversation_summaries.db");

            Assert.Equal(5, Antigravity.ConversationFiles(id, home).Count);
            Assert.Null(Antigravity.DeleteConversation(id, home));

            Assert.Empty(Antigravity.ConversationFiles(id, home));
            Assert.False(Directory.Exists(Path.Combine(home, "brain", id)));
            Assert.True(File.Exists(Path.Combine(home, "brain", other, "x.txt")));
            Assert.True(File.Exists(Path.Combine(home, "conversations", other + ".db")));
            Assert.True(File.Exists(Path.Combine(home, "history.jsonl")));
            Assert.True(File.Exists(Path.Combine(home, "conversation_summaries.db")));
            // Gone already: nothing to do.
            Assert.Null(Antigravity.DeleteConversation(id, home));
        }
        finally
        {
            Directory.Delete(home, recursive: true);
        }
    }

    [Fact]
    public void Deletes_the_sub_conversations_agy_started_for_it_too()
    {
        var home = Directory.CreateTempSubdirectory("reframe-agy-").FullName;
        try
        {
            const string parent = "0c9dd5e1-7e58-4747-ba6d-40895e3db25c", child = "21111111-2222-3333-4444-555555555555",
                grandchild = "31111111-2222-3333-4444-555555555555", kept = "41111111-2222-3333-4444-555555555555",
                stranger = "51111111-2222-3333-4444-555555555555";
            void Conversation(string id, string? from)
            {
                var logs = Directory.CreateDirectory(Path.Combine(home, "brain", id, ".system_generated", "logs")).FullName;
                var first = from is null
                    ? """{"step_index":0,"source":"USER","type":"USER_INPUT","content":"<USER_REQUEST>hi</USER_REQUEST>"}"""
                    : $$"""{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"[Message] sender={{from}} priority=HIGH content=Edit it"}""";
                File.WriteAllText(Path.Combine(logs, "transcript_full.jsonl"), first + "\n{}\n");
                File.WriteAllText(Path.Combine(Directory.CreateDirectory(Path.Combine(home, "conversations")).FullName, id + ".db"), "x");
            }
            Conversation(parent, null);
            Conversation(child, parent);
            Conversation(grandchild, child);
            Conversation(kept, parent);
            Conversation(stranger, null);

            Assert.Equal(new[] { child, grandchild, kept }, Antigravity.SubConversations(parent, home).Order(StringComparer.Ordinal).ToArray());
            Assert.Empty(Antigravity.SubConversations(stranger, home));
            Assert.Equal(parent, Antigravity.StartedBy(child, home));
            Assert.Equal("", Antigravity.StartedBy(parent, home));
            Assert.Null(Antigravity.StartedBy("61111111-2222-3333-4444-555555555555", home));
            Assert.Null(Antigravity.DeleteConversation(parent, home, new HashSet<string> { kept }));

            Assert.Empty(Antigravity.ConversationFiles(parent, home));
            Assert.Empty(Antigravity.ConversationFiles(child, home));
            Assert.Empty(Antigravity.ConversationFiles(grandchild, home));
            Assert.NotEmpty(Antigravity.ConversationFiles(kept, home));
            Assert.NotEmpty(Antigravity.ConversationFiles(stranger, home));
        }
        finally
        {
            Directory.Delete(home, recursive: true);
        }
    }

    [Fact]
    public void Touches_nothing_for_an_id_that_is_not_a_conversation_id()
    {
        Assert.Empty(Antigravity.ConversationFiles("..", Path.GetTempPath()));
        Assert.Empty(Antigravity.ConversationFiles("", Path.GetTempPath()));
        Assert.Empty(Antigravity.ConversationFiles(@"..\brain", Path.GetTempPath()));
    }

    [Fact]
    public void Reads_the_title_agys_rename_wrote()
    {
        Assert.Equal("EPIC Free Games Tracker", Antigravity.TitleOf("title:\"EPIC Free Games Tracker\" last_user_view_time:{seconds:1797692240 nanos:73565200} marked_as_unread:false"));
        Assert.Equal("Caf\u00e9 \"x\" \\ y", Antigravity.TitleOf(@"title:""Caf\303\251 \""x\"" \\ y"""));
        Assert.Null(Antigravity.TitleOf("last_user_view_time:{seconds:1} marked_as_unread:false"));
        Assert.Null(Antigravity.TitleOf("subtitle:\"no\""));
        Assert.Null(Antigravity.TitleOf("title:\"unterminated"));
    }
}
