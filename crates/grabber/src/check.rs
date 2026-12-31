//! Asks servers how large files are and whether they are still there.

use std::collections::{HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE,
    HeaderValue, RANGE, REFERER, USER_AGENT,
};
use reqwest::redirect::{self, Policy};
use reqwest::{Client, Method, Response, StatusCode, Url};

use crate::{Group, Page, group};

/// Servers get no more questions than this at the same time.
const AT_ONCE: usize = 4;
const PATIENCE: Duration = Duration::from_secs(20);
const MOST_REDIRECTS: usize = 10;
/// The largest page that is read.
const LARGEST_PAGE: usize = 8 << 20;

const OXIHAUL: &str = concat!("Oxihaul/", env!("CARGO_PKG_VERSION"));

/// What a server said about a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ready {
        size: Option<u64>,
        /// The name that the server gives the file.
        name: Option<String>,
        /// From the type that the server gives the file.
        group: Group,
    },
    /// A web page, not a file.
    Page,
    /// Asks for a sign-in, or doesn't allow it.
    Refused,
    Missing,
    /// Asked for fewer questions, so it gets no more. The file may be fine.
    Busy,
    /// Answered with another error.
    Failed(u16),
    /// Didn't answer.
    Unreachable,
    /// A page on the internet has no business in the local network.
    Private,
}

/// Asks without cookies, so it can only see what everyone can.
#[derive(Clone, Debug)]
pub struct Checker {
    client: Client,
    /// The page with the links. `None` if someone gave them.
    page: Option<Url>,
    user_agent: HeaderValue,
}

impl Checker {
    /// `user_agent` is what the browser with the page calls itself. `None` if the
    /// system can't make secure connections.
    pub fn new(page: Option<Url>, user_agent: Option<&str>) -> Option<Self> {
        let user_agent = user_agent.and_then(|name| HeaderValue::from_str(name).ok());
        Some(Self {
            client: Client::builder()
                .connect_timeout(PATIENCE / 2)
                .read_timeout(PATIENCE)
                .http1_only()
                .referer(false)
                .redirect(Policy::custom(follow))
                .build()
                .ok()?,
            page,
            user_agent: user_agent.unwrap_or(HeaderValue::from_static(OXIHAUL)),
        })
    }

    /// Asks for every link, a few at a time. Dropping this stops it.
    pub async fn check_all(&self, links: Vec<(usize, Url)>, tell: impl Fn(usize, Status)) {
        let waiting = Mutex::new(VecDeque::from(links));
        let busy = Mutex::new(HashSet::new());
        let work = || async {
            loop {
                let next = lock(&waiting).pop_front();
                let Some((number, url)) = next else {
                    break;
                };
                let site = url.host_str().unwrap_or_default().to_owned();
                if lock(&busy).contains(&site) {
                    tell(number, Status::Busy);
                    continue;
                }
                let status = self.check(url).await;
                if status == Status::Busy {
                    lock(&busy).insert(site);
                }
                tell(number, status);
            }
        };
        const { assert!(AT_ONCE == 4) };
        tokio::join!(work(), work(), work(), work());
    }

    async fn check(&self, url: Url) -> Status {
        if is_private(&url) && !self.page.as_ref().is_none_or(is_private) {
            return Status::Private;
        }
        // A server can send its answer drop by drop.
        let answer = tokio::time::timeout(PATIENCE * 2, self.ask_both_ways(url));
        answer.await.unwrap_or(Status::Unreachable)
    }

    async fn ask_both_ways(&self, url: Url) -> Status {
        let first = match self.ask(Method::HEAD, url.clone()).await {
            Ok(answer) => read(&answer),
            Err(_) => Status::Unreachable,
        };
        let again = match first {
            // Some servers only answer when asked for the file itself.
            Status::Failed(_) | Status::Missing | Status::Unreachable | Status::Refused => true,
            Status::Ready { size, .. } => size.is_none(),
            Status::Page | Status::Busy | Status::Private => false,
        };
        if !again {
            return first;
        }
        // Its data is never read.
        match self.ask(Method::GET, url).await {
            Ok(answer) => read(&answer),
            Err(_) => first,
        }
    }

    async fn ask(&self, method: Method, url: Url) -> reqwest::Result<Response> {
        let referer = self.page.as_ref();
        let referer = referer.and_then(|page| crate::referer(page, &url));
        let mut request = self.client.request(method.clone(), url);
        if let Some(referer) = referer {
            request = request.header(REFERER, referer);
        }
        if method == Method::GET {
            request = request.header(RANGE, "bytes=0-0");
        }
        request
            .header(USER_AGENT, self.user_agent.clone())
            // The size has to be that of the file itself.
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
    }

    /// Gets a page and finds what is on it. Gives `Ok(None)` if the link leads to
    /// a file.
    /// `cookies` are those that a click on the link would send too. A redirect to
    /// another site leaves them out.
    pub async fn fetch(&self, url: &Url, cookies: Option<&str>) -> Result<Option<Page>, Status> {
        let mut request = self.client.get(url.clone());
        if let Some(referer) = self
            .page
            .as_ref()
            .and_then(|page| crate::referer(page, url))
        {
            request = request.header(REFERER, referer);
        }
        if let Some(mut cookies) = cookies.and_then(|text| HeaderValue::from_str(text).ok()) {
            cookies.set_sensitive(true);
            request = request.header(COOKIE, cookies);
        }
        let request = request
            .header(USER_AGENT, self.user_agent.clone())
            .header(ACCEPT_ENCODING, "identity")
            .send();
        let mut answer = request.await.map_err(|_| Status::Unreachable)?;
        match read(&answer) {
            Status::Page => {}
            Status::Ready { .. } => return Ok(None),
            problem => return Err(problem),
        }
        let mut html = Vec::new();
        while let Some(part) = answer.chunk().await.map_err(|_| Status::Unreachable)? {
            html.extend_from_slice(&part);
            if html.len() > LARGEST_PAGE {
                html.truncate(LARGEST_PAGE);
                break;
            }
        }
        let url = answer.url().clone();
        // Takes a moment for a large page.
        tokio::task::spawn_blocking(move || Page::read(&url, &String::from_utf8_lossy(&html)))
            .await
            .map(Some)
            .map_err(|_| Status::Page)
    }
}

fn lock<T>(shared: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn follow(attempt: redirect::Attempt<'_>) -> redirect::Action {
    let first = attempt.previous().first();
    let intrudes = is_private(attempt.url()) && !first.is_some_and(is_private);
    if intrudes || attempt.previous().len() > MOST_REDIRECTS {
        attempt.error("too many redirects, or into the local network")
    } else {
        attempt.follow()
    }
}

fn read(answer: &Response) -> Status {
    let status = answer.status();
    match status {
        _ if status.is_success() => {}
        // An empty file has no first byte.
        StatusCode::RANGE_NOT_SATISFIABLE => {
            return Status::Ready {
                size: Some(0),
                name: None,
                group: Group::Other,
            };
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Status::Refused,
        StatusCode::NOT_FOUND | StatusCode::GONE => return Status::Missing,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => return Status::Busy,
        _ => return Status::Failed(status.as_u16()),
    }
    let header = |name| answer.headers().get(name);
    let text = |name| header(name).and_then(|value: &HeaderValue| value.to_str().ok());
    let disposition = header(CONTENT_DISPOSITION).map(HeaderValue::as_bytes);
    let media_type = text(CONTENT_TYPE).unwrap_or_default().to_ascii_lowercase();
    let is_page =
        media_type.starts_with("text/html") || media_type.starts_with("application/xhtml");
    let attached = disposition.is_some_and(|text| {
        text.get(..10)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"attachment"))
    });
    if is_page && !attached {
        return Status::Page;
    }
    let size = if status == StatusCode::PARTIAL_CONTENT {
        text(CONTENT_RANGE).and_then(|range| range.rsplit_once('/')?.1.parse().ok())
    } else {
        // Some servers answer `0` to `HEAD` for everything.
        text(CONTENT_LENGTH)
            .and_then(|length| length.parse().ok())
            .filter(|&length| length > 0)
    };
    Status::Ready {
        size,
        name: disposition.map(|text| oxihaul_engine::file_name(Some(text), answer.url())),
        group: group::Group::by_media_type(&media_type),
    }
}

/// Whether an address belongs to this computer or the local network.
fn is_private(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches([']', '.']);
    let Ok(address) = host.parse::<IpAddr>() else {
        return !host.contains('.')
            || [".localhost", ".local", ".lan", ".home.arpa", ".internal"]
                .iter()
                .any(|end| host.ends_with(end));
    };
    match address.to_canonical() {
        IpAddr::V4(address) => {
            address.is_loopback()
                || address.is_private()
                || address.is_link_local()
                || address.is_unspecified()
                || address.is_broadcast()
                // Shared by the customers of a provider.
                || (address.octets()[0] == 100 && address.octets()[1] & 0xC0 == 64)
        }
        IpAddr::V6(address) => {
            address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_local_network() {
        for (link, expected) in [
            ("http://localhost/", true),
            ("http://router/", true),
            ("http://nas.local./", true),
            ("http://127.0.0.1:80/", true),
            // Another way to write 127.0.0.1.
            ("http://2130706433/", true),
            ("http://192.168.1.1/", true),
            ("http://169.254.169.254/", true),
            ("http://100.64.0.1/", true),
            ("http://[::1]/", true),
            ("http://[fd00::1]/", true),
            ("http://[::ffff:10.0.0.1]/", true),
            ("http://8.8.8.8/", false),
            ("http://[2001:4860:4860::8888]/", false),
            ("https://example.com/", false),
        ] {
            assert_eq!(is_private(&Url::parse(link).unwrap()), expected, "{link}");
        }
    }
}
