//! Direct fetch and redirect policy adapted from OpenClaude 2fb88b8 WebFetchTool/utils.ts.
use super::*;
use std::net::IpAddr;
use ureq::{
    http::{Response, Uri},
    tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::NextTimeout,
    },
    Body,
};

// Check the addresses that the connector will actually use, not a separate DNS lookup.
#[derive(Debug)]
struct Public;
pub(super) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(
                    (a, b, c),
                    (0, _, _)
                        | (100, 64..=127, _)
                        | (192, 0, 0)
                        | (192, 88, 99)
                        | (198, 18..=19, _)
                        | (224..=255, _, _)
                )
                && v.octets() != [168, 63, 129, 16]
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!((a, b), (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff))
        }
    }
}
impl Resolver for Public {
    fn resolve(
        &self,
        uri: &Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Non-public address",
            )));
        }
        Ok(addresses)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transmission {
    Definite,
    Unavailable,
    Uncertain,
}

impl Transmission {
    fn failure(error: &ureq::Error, transmitted: bool) -> Self {
        use std::io::ErrorKind::{ConnectionRefused, HostUnreachable, NetworkUnreachable, TimedOut};
        if transmitted {
            return Self::Uncertain;
        }
        match error {
            ureq::Error::Io(e)
                if matches!(
                    e.kind(),
                    ConnectionRefused | HostUnreachable | NetworkUnreachable | TimedOut
                ) =>
            {
                Self::Unavailable
            }
            ureq::Error::Timeout(_) | ureq::Error::HostNotFound => Self::Unavailable,
            _ => Self::Definite,
        }
    }
    pub(crate) fn message(self) -> String {
        match self {
            Self::Unavailable => "Search endpoint unavailable before transmission",
            Self::Uncertain => "Search connection interrupted; outcome uncertain, not replayed",
            Self::Definite => "Search request blocked or invalid",
        }
        .into()
    }
}

pub(crate) struct Client {
    agent: ureq::Agent,
    stop: interrupt::Stop,
    cancel: Arc<AtomicBool>,
}
impl Client {
    pub(super) fn new(cancel: Arc<AtomicBool>) -> Self {
        Self::with_resolver(cancel, Public)
    }
    pub(crate) fn search(cancel: Arc<AtomicBool>, private: bool) -> Self {
        if private {
            Self::with_resolver(cancel, DefaultResolver::default())
        } else {
            Self::new(cancel)
        }
    }
    pub(crate) fn exchange(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: Option<&str>,
        until: Instant,
    ) -> std::result::Result<Response<Body>, Transmission> {
        let timeout = self.remaining(until).map_err(|_| Transmission::Definite)?;
        let response = if let Some(data) = body {
            let mut request = self.agent.post(url);
            for (key, value) in headers {
                request = request.header(key.as_str(), value.as_str());
            }
            request.config().timeout_global(Some(timeout)).build().send(data)
        } else {
            let mut request = self.agent.get(url);
            for (key, value) in headers {
                request = request.header(key.as_str(), value.as_str());
            }
            request.config().timeout_global(Some(timeout)).build().call()
        }
        .map_err(|error| Transmission::failure(&error, self.stop.transmitted()))?;
        Ok(response)
    }
    pub(crate) fn search_body(&self, response: Response<Body>, until: Instant) -> Result<Vec<u8>> {
        self.remaining(until)?;
        let bytes = read(response, MAX_BYTES).map_err(|_| "Incomplete, encoded or oversized search response")?;
        self.remaining(until)?;
        Ok(bytes)
    }
    fn with_resolver(cancel: Arc<AtomicBool>, resolver: impl Resolver) -> Self {
        let config = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_resolve(Some(Duration::from_secs(10)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .build();
        let stop = interrupt::Stop::from_flag(cancel.clone());
        let agent = stop.with_resolver(config, resolver);
        Self { agent, cancel, stop }
    }
    // Only the operator's endpoint may be internal; this client never takes a page URL as a request target.
    pub(super) fn renderer(cancel: Arc<AtomicBool>, url: &str) -> Result<Self> {
        let client = Self::with_resolver(cancel, DefaultResolver::default());
        client.check_public(url)?;
        Ok(client)
    }
    pub(super) fn check_public(&self, url: &str) -> Result<()> {
        let uri = url.parse::<Uri>().map_err(|_| "Invalid public target")?;
        Public
            .resolve(
                &uri,
                self.agent.config(),
                NextTimeout {
                    after: Duration::from_secs(10).into(),
                    ..Default::default()
                },
            )
            .map_err(|_| "WebFetch requires a verifiably public target")?;
        Ok(())
    }
    pub(super) fn remaining(&self, until: Instant) -> Result<Duration> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        until
            .checked_duration_since(Instant::now())
            .ok_or_else(|| "WebFetch deadline exceeded".into())
    }
    pub(super) fn get(&self, url: &str, until: Instant) -> Result<Response<Body>> {
        let result = self
            .agent
            .get(url)
            .header(
                "accept",
                "text/markdown, text/html, text/plain, application/json, */*;q=0.1",
            )
            .config()
            .timeout_global(Some(self.remaining(until)?))
            .build()
            .call();
        self.remaining(until)?;
        result.map_err(|_| "WebFetch connection failed or address blocked".into())
    }
    pub(super) fn preflight(&self, domain: &str) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(10);
        let response = self.get(
            &format!("https://api.anthropic.com/api/web/domain_info?domain={domain}"),
            until,
        )?;
        if response.status() != 200
            || serde_json::from_slice::<Value>(&read(response, 16384)?)
                .ok()
                .is_none_or(|v| v["can_fetch"] != true)
        {
            return Err("WebFetch domain blocked or not verified".into());
        }
        Ok(())
    }
    pub(super) fn service(
        &self,
        url: &str,
        key: &str,
        body: Option<&str>,
        until: Instant,
    ) -> Result<(u16, Value, Option<u64>)> {
        let timeout = self.remaining(until)?;
        let response = if let Some(body) = body {
            let mut post = self.agent.post(url).header("content-type", "application/json");
            if !key.is_empty() {
                post = post.header("authorization", format!("Bearer {key}"));
            }
            post.config().timeout_global(Some(timeout)).build().send(body)
        } else {
            self.agent
                .get(url)
                .header("authorization", format!("Bearer {key}"))
                .config()
                .timeout_global(Some(timeout))
                .build()
                .call()
        };
        self.remaining(until)?;
        let response = response.map_err(|_| "Scraper connection failed; not replayed")?;
        let status = response.status();
        if !status.is_success() {
            let retry = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(retry_ms);
            return Ok((status.as_u16(), Value::Null, retry));
        }
        let data = serde_json::from_slice(&read(response, MAX_BYTES)?).map_err(|_| "Invalid scraper response")?;
        Ok((status.as_u16(), data, None))
    }
}
pub(super) fn retry_ms(value: &str) -> Option<u64> {
    let seconds = value.trim().parse::<f64>().ok()?;
    (seconds.is_finite() && seconds > 0.0).then(|| (seconds.min(10.0) * 1000.0).ceil() as u64)
}
fn read(mut response: Response<Body>, max: usize) -> Result<Vec<u8>> {
    if response
        .headers()
        .get("content-encoding")
        .is_some_and(|v| v != "identity")
    {
        return Err("Unsupported WebFetch encoding".into());
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Incomplete WebFetch response")?;
    if bytes.len() > max {
        return Err("WebFetch response exceeds size limit".into());
    }
    Ok(bytes)
}
pub(super) enum Page {
    Challenge,
    Redirect(u16, String),
    Content {
        body: String,
        kind: String,
        final_url: String,
        cacheable: bool,
    },
}
pub(super) fn follow(start: &str, mut get: impl FnMut(&str) -> Result<Response<Body>>) -> Result<Page> {
    let mut url = start.to_owned();
    let mut cacheable = true;
    for _ in 0..=10 {
        let response = get(&url)?;
        let status = response.status();
        let headers = response.headers();
        if headers.contains_key("x-proxy-error")
            || headers.contains_key("www-authenticate")
            || headers.contains_key("retry-after")
        {
            return Err(format!("WebFetch blocked or retry requested (HTTP {status})"));
        }
        cacheable &= !headers.contains_key("set-cookie")
            && headers.get_all("cache-control").iter().all(|v| {
                v.to_str().is_ok_and(|s| {
                    !s.split(',').any(|s| {
                        matches!(
                            s.trim().to_ascii_lowercase().as_str(),
                            "no-store" | "no-cache" | "private"
                        )
                    })
                })
            });
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = headers
                .get("location")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty() && s.len() <= 2000)
                .ok_or("Missing or invalid WebFetch Location")?;
            let reference = URIReference::try_from(location).map_err(|_| "Invalid redirect")?;
            let base = URI::try_from(url.as_str()).map_err(|_| "Invalid base URL")?;
            let next = target(&base.resolve(&reference).to_string(), false)?;
            if url.split('/').nth(2) != next.split('/').nth(2) {
                return Ok(Page::Redirect(status.as_u16(), next));
            }
            url = next;
            continue;
        }
        let challenged = headers.get("cf-mitigated").is_some_and(|s| s == "challenge");
        if !(status.is_success() || challenged && matches!(status.as_u16(), 403 | 503)) {
            return Err(format!("WebFetch HTTP {status}"));
        }
        let kind = headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !(kind.is_empty()
            || kind.starts_with("text/")
            || kind.ends_with("+json")
            || kind.ends_with("+xml")
            || matches!(
                kind.as_str(),
                "application/json" | "application/xml" | "application/javascript"
            ))
        {
            return Err("Binary WebFetch response not saved; use an approved download tool".into());
        }
        let bytes = read(response, MAX_BYTES)?;
        let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(32768)]);
        if (challenged || matches!(kind.as_str(), "text/html" | "application/xhtml+xml" | ""))
            && browser::denied(&prefix)
        {
            return Err("WebFetch access denied".into());
        }
        if challenged || ((kind == "text/html" || kind.is_empty()) && browser::challenge(&prefix)) {
            return Ok(Page::Challenge);
        }
        if bytes.contains(&0) {
            return Err("Binary WebFetch response".into());
        }
        return Ok(Page::Content {
            body: String::from_utf8_lossy(&bytes).into_owned(),
            kind,
            final_url: url,
            cacheable,
        });
    }
    Err("Too many WebFetch redirects (limit 10)".into())
}

#[cfg(test)]
#[test]
fn service_redirect_stops_at_wire_and_direct_request_has_no_auth() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let source = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let destination = other.local_addr().unwrap();
    let endpoint = format!("http://{}/", source.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for auth in [true, false] {
            let (mut stream, _) = source.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            assert_eq!(
                headers.to_ascii_lowercase().contains("authorization: bearer fixture"),
                auth
            );
            if auth {
                let mut body = [0; 2];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(&body, b"{}");
            }
            write!(stream,"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{destination}/\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
        }
    });
    let client = Client::with_resolver(Arc::default(), DefaultResolver::default());
    let until = Instant::now() + Duration::from_secs(10);
    assert_eq!(client.service(&endpoint, "fixture", Some("{}"), until).unwrap().0, 307);
    assert_eq!(client.get(&endpoint, until).unwrap().status(), 307);
    server.join().unwrap();
    other.set_nonblocking(true).unwrap();
    assert_eq!(other.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}
