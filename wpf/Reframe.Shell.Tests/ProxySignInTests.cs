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

    [Fact]
    public void Takes_the_authorization_address_from_the_login_output()
    {
        Assert.Null(ProxySignIn.AuthorizeUrl("Open this URL in your browser to authorize:"));
        Assert.Null(ProxySignIn.AuthorizeUrl("  https://example.com/oauth/authorize?a=1"));
        var url = ProxySignIn.AuthorizeUrl("  https://auth.openai.com/oauth/authorize?response_type=code&amp;client_id=x&amp;state=y");
        Assert.Equal("https://auth.openai.com/oauth/authorize?response_type=code&client_id=x&state=y", url);
    }
}
