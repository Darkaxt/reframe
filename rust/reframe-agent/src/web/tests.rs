use super::*;
use ureq::{http::Response, Body};

fn redirect(location: &str) -> Result<Response<Body>> {
    Response::builder()
        .status(302)
        .header("location", location)
        .body(Body::builder().data(""))
        .map_err(|e| e.to_string())
}
#[test]
fn redirects_never_contact_a_second_origin_or_forward_credentials() {
    let url = target("http://Example.org:80/a/b?q=one#ignored", true).unwrap();
    assert_eq!(url, "https://example.org/a/b?q=one");
    for invalid in [
        "https://name:fixture@example.org/",
        "file:///test",
        "https://localhost/",
        "https://127.0.0.1/",
        "https://example.org\\@other.org/",
    ] {
        assert!(target(invalid, true).is_err());
    }
    for ip in [
        "127.0.0.1",
        "10.1.1.1",
        "169.254.169.254",
        "::1",
        "fc00::1",
        "::ffff:127.0.0.1",
    ] {
        assert!(!http::public(ip.parse().unwrap()));
    }
    assert!(http::public("93.184.216.34".parse().unwrap()));
    let mut seen = vec![];
    let page = http::follow(&url, |next| {
        seen.push(next.to_owned());
        match seen.len() {
            1 => redirect("../next"),
            2 => redirect("//www.example.org/final"),
            _ => unreachable!(),
        }
    })
    .unwrap();
    assert_eq!(seen, [&url, "https://example.org/next"]);
    assert!(matches!(page,http::Page::Redirect(302,to) if to=="https://www.example.org/final"));
    assert!(matches!(
        http::follow(&url, |_| redirect("https://example.org:8443/")),
        Ok(http::Page::Redirect(..))
    ));
    for bad in ["https://a:b@other.org/", "http://example.org/", "/loop", ""] {
        assert!(http::follow(&url, |_| redirect(bad)).is_err());
    }
}
#[test]
fn bounded_page_errors_html_and_markdown() {
    let url = "https://example.org/";
    let fetch = |status: u16, kind: &str, n: u64| {
        http::follow(url, |_| {
            Ok(Response::builder()
                .status(status)
                .header("content-type", kind)
                .header("cache-control", "no-store")
                .body(Body::builder().reader(std::io::repeat(b'a').take(n)))
                .unwrap())
        })
    };
    assert!(fetch(403, "text/plain", 1).is_err());
    assert!(fetch(200, "application/octet-stream", 1).is_err());
    assert!(fetch(200, "text/plain", MAX_BYTES as u64 + 1).is_err());
    assert!(matches!(fetch(200,"text/plain",2),Ok(http::Page::Content{body,cacheable:false,..}) if body=="aa"));
    for status in [200, 403, 503, 429, 401] {
        let result = http::follow(url, |_| {
            Ok(Response::builder()
                .status(status)
                .header("content-type", "text/html")
                .body(Body::builder().data("<title>Just a moment...</title>"))
                .unwrap())
        });
        assert_eq!(
            matches!(result, Ok(http::Page::Challenge)),
            matches!(status, 200 | 403 | 503)
        );
    }
    let converted=markdown::convert("<head><title>hidden</title></head><h2>A &amp; B</h2><script>hidden</script><p><a href='/x'>link</a></p><pre> a\n b</pre>",&AtomicBool::new(false)).unwrap();
    assert!(
        converted.contains("## A & B")
            && converted.contains("[link](/x)")
            && converted.contains(" a\n b")
            && !converted.contains("hidden")
    );
    assert!(markdown::trusted("https://github.com/anthropics/docs"));
    assert!(!markdown::trusted("https://github.com/anthropics-other/docs"));
    assert!(bounded_text("😀".repeat(MAX_TEXT + 1)).ends_with("[Content truncated due to length...]"));
}
#[test]
fn policy_and_approval_precede_cache_and_extraction() {
    struct Review(bool, usize);
    impl Ui for Review {
        fn approve(&mut self, name: &str, input: &Value) -> bool {
            assert_eq!(name, "WebFetch");
            assert_eq!(input["url"], "https://example.org/");
            assert_eq!(input["destination"], Route::Direct.description());
            self.1 += 1;
            self.0
        }
        fn delta(&mut self, _: &str) -> Result<()> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    provider.test_error = Some((503, "fixture".into()));
    let mut s = Session::open(dir.path(), &path, false, provider, Arc::default()).unwrap();
    let mut ui = Review(false, 0);
    let input = json!({"url":"http://EXAMPLE.org","prompt":"extract","mode":"direct"});
    s.web.put("https://example.org/", "synthetic page".into(), false);
    s.policy = permissions::Policy::parse(
        &json!({"permissions":{"deny":["WebFetch(domain:example.org)"],"allow":["WebFetch"]}}),
    )
    .unwrap();
    assert!(s.call("WebFetch", &input, "deny", &mut ui, false).is_err());
    assert_eq!(ui.1, 0);
    s.policy = permissions::Policy::parse(
        &json!({"permissions":{"defaultMode":"dontAsk","allow":["WebFetch(domain:example.org)"]}}),
    )
    .unwrap();
    assert!(s.visible(&schema()));
    assert!(s.call("WebFetch", &input, "ask", &mut ui, false).is_err());
    assert_eq!(ui.1, 1);
    ui.0 = true;
    let answer = s.call("WebFetch", &input, "cache", &mut ui, false).unwrap();
    assert!(answer.as_str().unwrap().ends_with("synthetic page"));
    assert_eq!(ui.1, 2);
    s.cancel.store(true, Ordering::Release);
    assert_eq!(apply(&s, "extract", "page").unwrap_err(), "Cancelled");
}
