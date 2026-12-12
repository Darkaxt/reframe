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

            Assert.Equal(6, Antigravity.ConversationFiles(id, home).Count);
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
    public void Touches_nothing_for_an_id_that_is_not_a_conversation_id()
    {
        Assert.Empty(Antigravity.ConversationFiles("..", Path.GetTempPath()));
        Assert.Empty(Antigravity.ConversationFiles("", Path.GetTempPath()));
        Assert.Empty(Antigravity.ConversationFiles(@"..\brain", Path.GetTempPath()));
    }
}
