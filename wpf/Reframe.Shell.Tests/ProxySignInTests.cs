using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ProxySignInTests
{
    [Theory]
    [InlineData(1, "Not authenticated\n", false)]
    [InlineData(1, "Token expired; sign in again", false)]
    [InlineData(0, "Authenticated as someone (plan: plus)", true)]
    [InlineData(2, "error: something else", null)]
    public void Reads_the_status_output(int exit, string output, bool? expected) => Assert.Equal(expected, ProxySignIn.Read(exit, output));
}
