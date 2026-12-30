namespace Reframe.Shell.Core;

/// <summary>The images before a text, for <see cref="ImagePaste"/>: the same record and the same looks as the text has (#927). The set that was seen
/// whole is a record without words, and the next image goes behind it as its path, until the set with that one is seen.</summary>
public sealed partial class PromptTyper
{
    /// <summary>An image is on its way: its path, or the mark that takes its place, has not come up yet.</summary>
    bool adding;

    /// <summary>A look at the prompt, which counts for the record as every other.</summary>
    public Task<ClientScreen.Look?> SeeAsync() => LookAsync();

    /// <summary>Whether the last looks showed just so many images and never lost one of them.</summary>
    public bool HasImages(int count) => !adding && Sent is { Own: true } sent && sent.Text == new SentText("", count);

    /// <summary>What was put there is not known to stand there any more.</summary>
    public bool Lost => Sent is { Own: false };

    /// <summary>Writes an image's path behind the <paramref name="count"/> that were seen.</summary>
    public Task AddImageAsync(string path, int count)
    {
        ready = null;
        Sent = new(new SentText(path, count), DateTimeOffset.Now, process(), Entered: false);
        (adding, whole) = (true, false);
        return write(PasteText.Prepare(path, true));
    }

    /// <summary>Takes the images out again: the set that was seen last, or that with the path of the one not taken behind it. True when the
    /// prompt was seen empty.</summary>
    public Task<bool> TakeImagesOutAsync()
    {
        adding = false;
        return TakeOutAsync();
    }
}
