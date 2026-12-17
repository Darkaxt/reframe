using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class AgentArchiveTests : IDisposable
{
    private const string Id = "a51f6eef-059c-4732-8d15-c4b2d2448e65";
    private const string Original = "{\"message\":\"one\"}\n";
    private readonly string root = Path.Combine(Path.GetTempPath(), "reframe-agent-archive-test-" + Guid.NewGuid().ToString("N"));
    private string Profile => Path.Combine(root, "profile");
    private string ArchiveRoot => Path.Combine(root, "archives");
    private string Transcript => Path.Combine(Profile, "agent-sessions", Id + ".jsonl");

    public AgentArchiveTests()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(Transcript)!);
        File.WriteAllText(Transcript, Original);
    }

    [Fact]
    public void ArchiveAndRestoreUseTheAgentIdAndLeaveSiblingHistoryAlone()
    {
        var sibling = Path.Combine(Path.GetDirectoryName(Transcript)!, Guid.NewGuid() + ".jsonl");
        File.WriteAllText(sibling, "other session");
        var prepared = AgentArchive.Prepare(Profile, Id);
        Assert.Equal(1L, prepared.Files);
        Assert.Equal((long)Original.Length, prepared.Bytes);
        var (archive, sha) = AgentArchive.Retire(Profile, prepared, ArchiveRoot)!.Value;
        Assert.False(File.Exists(Transcript));
        Assert.Equal("other session", File.ReadAllText(sibling));
        var entry = new ArchiveEntry { Id = Id, AgentThreadId = Guid.NewGuid().ToString(), Archive = archive, Sha256 = sha };
        AgentArchive.Restore(Profile, entry);
        Assert.Equal(Original, File.ReadAllText(Transcript));
        File.WriteAllText(Transcript, "new live history");
        Assert.Throws<IOException>(() => AgentArchive.Restore(Profile, entry));
        Assert.Equal("new live history", File.ReadAllText(Transcript));
    }

    [Fact]
    public void ChangedBytesOfTheSameLengthAreNotDeletedAfterConfirmation()
    {
        var prepared = AgentArchive.Prepare(Profile, Id);
        var changed = Original.Replace("one", "two");
        File.WriteAllText(Transcript, changed);
        Assert.Throws<InvalidDataException>(() => AgentArchive.Retire(Profile, prepared, null));
        Assert.Equal(changed, File.ReadAllText(Transcript));
        Assert.Null(AgentArchive.Retire(Profile, AgentArchive.Prepare(Profile, Id), null));
        Assert.False(File.Exists(Transcript));
    }

    [Fact]
    public void WriterHandlePreventsRetirementEvenBeforeTheWriterTakesItsRangeLock()
    {
        var prepared = AgentArchive.Prepare(Profile, Id);
        using var writer = new FileStream(Path.ChangeExtension(Transcript, ".lock"), FileMode.Open, FileAccess.Write, FileShare.ReadWrite);
        Assert.Throws<IOException>(() => AgentArchive.Retire(Profile, prepared, ArchiveRoot));
        Assert.Equal(Original, File.ReadAllText(Transcript));
        Assert.False(Directory.Exists(ArchiveRoot));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void RestoreRefusesWrongDigestOrWrongEntryWithoutCreatingLiveHistory(bool wrongDigest)
    {
        File.Delete(Transcript);
        Directory.CreateDirectory(ArchiveRoot);
        var path = Path.Combine(ArchiveRoot, "bad.zip");
        using (var zip = ZipFile.Open(path, ZipArchiveMode.Create))
        using (var writer = new StreamWriter(zip.CreateEntry(wrongDigest ? Id + ".jsonl" : "wrong.jsonl").Open()))
            writer.Write(Original);
        var sha = wrongDigest ? new string('0', 64) : Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)));
        var entry = new ArchiveEntry { Id = Id, Archive = path, Sha256 = sha };
        Assert.Throws<InvalidDataException>(() => AgentArchive.Restore(Profile, entry));
        Assert.False(File.Exists(Transcript));
        Assert.True(File.Exists(path));
    }

    [Fact]
    public void NonGuidCannotSelectAnAlternateFile()
    {
        Assert.Throws<ArgumentException>(() => AgentArchive.Prepare(Profile, "../other"));
        Assert.Equal(Original, File.ReadAllText(Transcript));
    }

    public void Dispose() => Directory.Delete(root, recursive: true);
}
