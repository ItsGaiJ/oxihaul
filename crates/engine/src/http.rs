//! Asking servers for files, and understanding their answers.

use std::error::Error as _;
use std::time::{Duration, SystemTime};

use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, HeaderMap,
    HeaderName, HeaderValue, IF_RANGE, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER, USER_AGENT,
};
use reqwest::{Client, Response, StatusCode, Url};

use crate::{Error, names};

const OXIHAUL: &str = concat!("Oxihaul/", env!("CARGO_PKG_VERSION"));

pub fn client(connect_timeout: Duration) -> Result<Client, Error> {
    Client::builder()
        .user_agent(OXIHAUL)
        .connect_timeout(connect_timeout)
        // With HTTP/2, all segments would share one connection.
        .http1_only()
        // Don't tell other sites which link led to them.
        .referer(false)
        .build()
        .map_err(|error| Error::Network(describe(&error.without_url())))
}

pub fn parse_link(text: &str) -> Result<Url, Error> {
    Url::parse(text.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or(Error::BadLink)
}

/// The name of a site, from what someone typed: a name or a whole link.
pub fn site(text: &str) -> Option<String> {
    let text = text.trim();
    let link = if text.contains("://") {
        text.to_owned()
    } else {
        format!("http://{text}")
    };
    let url = parse_link(&link).ok()?;
    let host = url.host_str()?.trim_end_matches('.');
    // Most people mean the whole site.
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then(|| host.to_owned())
}

/// Who is asking. Some servers only give a file to the program that found it.
#[derive(Clone, Default)]
pub struct Visitor {
    user_agent: Option<HeaderValue>,
    /// A link on the site the cookies belong to, and the cookies.
    cookies: Option<(Url, HeaderValue)>,
}

impl Visitor {
    /// `url` is the link that `cookies` belong to. Fails for text that can't be
    /// sent to a server.
    pub fn new(url: &Url, user_agent: Option<&str>, cookies: Option<&str>) -> Result<Self, Error> {
        let header = |text: &str| {
            let mut value =
                HeaderValue::from_bytes(text.as_bytes()).map_err(|_| Error::BadHeader)?;
            // Keeps it out of debug output.
            value.set_sensitive(true);
            Ok::<_, Error>(value)
        };
        let cookies = cookies.map(header).transpose()?;
        Ok(Self {
            user_agent: user_agent.map(header).transpose()?,
            cookies: cookies.map(|cookies| (url.clone(), cookies)),
        })
    }
}

/// What to ask for.
pub struct Question<'a> {
    pub url: Url,
    pub visitor: &'a Visitor,
    pub page_url: Option<&'a str>,
    /// First byte, and the byte after the last. `None` asks for the whole file.
    pub range: Option<(u64, Option<u64>)>,
    /// Only continue if the file still matches this `ETag` or date.
    pub if_range: Option<&'a str>,
}

/// A useful answer.
pub enum Answer {
    /// Bytes from `start` up to but not including `end`.
    Part {
        response: Response,
        start: u64,
        end: u64,
        total: Option<u64>,
    },
    /// The whole file from the beginning.
    Whole {
        response: Response,
        size: Option<u64>,
    },
    /// The requested bytes don't exist. The server may say how many there are.
    OutOfRange { total: Option<u64> },
}

/// Why there's no useful answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Worth trying again.
    Temporary(String),
    /// The server wants fewer requests.
    Busy {
        message: String,
        wait: Option<Duration>,
    },
    /// The link doesn't work, or not any more.
    Expired(String),
    /// Trying again won't help.
    Final(String),
}

impl Refusal {
    pub fn into_message(self) -> String {
        match self {
            Self::Temporary(message)
            | Self::Busy { message, .. }
            | Self::Expired(message)
            | Self::Final(message) => message,
        }
    }
}

pub async fn ask(
    client: &Client,
    question: Question<'_>,
    timeout: Duration,
) -> Result<Answer, Refusal> {
    let origin = question.url.origin();
    let mut request = client
        .get(question.url)
        // Compressed answers would have different byte positions.
        .header(ACCEPT_ENCODING, "identity");
    if let Some(user_agent) = &question.visitor.user_agent {
        request = request.header(USER_AGENT, user_agent);
    }
    // After a redirect, segments go straight to the last link, which can be on
    // another site. On the way there, `reqwest` removes the cookies itself.
    if let Some((home, cookies)) = &question.visitor.cookies
        && home.origin() == origin
    {
        request = request.header(COOKIE, cookies);
    }
    if let Some((start, end)) = question.range {
        let last = end.map_or(String::new(), |end| (end - 1).to_string());
        request = request.header(RANGE, format!("bytes={start}-{last}"));
        if let Some(value) = question.if_range {
            request = request.header(IF_RANGE, value);
        }
    }
    if let Some(page) = question.page_url {
        request = request.header(REFERER, page);
    }
    let response = tokio::time::timeout(timeout, request.send())
        .await
        .map_err(|_| Refusal::Temporary("The server didn't answer in time.".into()))?
        .map_err(|error| {
            let link_is_bad = error.is_builder() || error.is_redirect();
            let message = describe(&error.without_url());
            if link_is_bad {
                Refusal::Final(message)
            } else {
                Refusal::Temporary(message)
            }
        })?;
    understand(response)
}

fn understand(response: Response) -> Result<Answer, Refusal> {
    let status = response.status();
    let message = format!("The server answered {status}.");
    match status {
        StatusCode::PARTIAL_CONTENT => match content_range(response.headers()) {
            Some((Some((start, end)), total)) => Ok(Answer::Part {
                response,
                start,
                end,
                total,
            }),
            _ => Err(Refusal::Final(
                "The server sent part of a file without saying which part.".into(),
            )),
        },
        StatusCode::OK => Ok(Answer::Whole {
            size: text(response.headers(), &CONTENT_LENGTH).and_then(|size| size.parse().ok()),
            response,
        }),
        StatusCode::RANGE_NOT_SATISFIABLE => Ok(Answer::OutOfRange {
            total: content_range(response.headers()).and_then(|(_, total)| total),
        }),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => Err(Refusal::Busy {
            message,
            wait: text(response.headers(), &RETRY_AFTER)
                .and_then(|value| retry_after(&value, SystemTime::now())),
        }),
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::GONE => Err(Refusal::Expired(message)),
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_EARLY => Err(Refusal::Temporary(message)),
        status if status.is_server_error() => Err(Refusal::Temporary(message)),
        _ => Err(Refusal::Final(message)),
    }
}

/// The name for a file, from the answer to `asked` or else from the link.
pub fn file_name(response: Option<&Response>, asked: &Url) -> String {
    let disposition = response.and_then(|response| response.headers().get(CONTENT_DISPOSITION));
    // After a redirect, the last link usually has the real name.
    let link = response.map_or(asked, Response::url);
    names::from_response(disposition.map(|value| value.as_bytes()), link)
}

pub fn text(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub fn etag(headers: &HeaderMap) -> Option<String> {
    text(headers, &ETAG)
}

pub fn last_modified(headers: &HeaderMap) -> Option<String> {
    text(headers, &LAST_MODIFIED)
}

/// Weak `ETag`s only promise that a file is similar, not the same.
pub fn is_strong(etag: &str) -> bool {
    !etag.starts_with("W/")
}

type ContentRange = (Option<(u64, u64)>, Option<u64>);

/// Reads `bytes 0-99/200`, `bytes 0-99/*` or `bytes */200`.
fn content_range(headers: &HeaderMap) -> Option<ContentRange> {
    let value = text(headers, &CONTENT_RANGE)?;
    let (range, total) = value.strip_prefix("bytes")?.trim().split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    let range = match range.trim() {
        "*" => None,
        range => {
            let (first, last) = range.split_once('-')?;
            let first: u64 = first.trim().parse().ok()?;
            let end = last.trim().parse::<u64>().ok()?.checked_add(1)?;
            if first >= end || total.is_some_and(|total| end > total) {
                return None;
            }
            Some((first, end))
        }
    };
    Some((range, total))
}

/// Reads seconds or a date.
fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

/// The whole chain of causes. The link must already be removed from the error.
pub fn describe(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        let text = error.to_string();
        if !message.contains(&text) {
            message += &format!(": {text}");
        }
        cause = error.source();
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_web_links() {
        assert!(parse_link(" https://a.test/b ").is_ok());
        for bad in [
            "",
            "a.test/b",
            "file:///etc/passwd",
            "ftp://a.test/b",
            "javascript:1",
            "http://",
        ] {
            assert!(parse_link(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn finds_the_name_of_a_site() {
        for (text, name) in [
            (" Example.com ", Some("example.com")),
            ("https://www.example.com/a?b", Some("example.com")),
            ("files.example.com:8080", Some("files.example.com")),
            ("bücher.example", Some("xn--bcher-kva.example")),
            ("127.0.0.1", Some("127.0.0.1")),
            ("", None),
            ("two words", None),
            ("ftp://example.com", None),
        ] {
            assert_eq!(site(text).as_deref(), name, "{text}");
        }
    }

    #[test]
    fn reads_content_range() {
        let read = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_RANGE, HeaderValue::from_str(value).unwrap());
            content_range(&headers)
        };
        assert_eq!(read("bytes 0-99/200"), Some((Some((0, 100)), Some(200))));
        assert_eq!(read("bytes 5-9/*"), Some((Some((5, 10)), None)));
        assert_eq!(read("bytes */0"), Some((None, Some(0))));
        for bad in [
            "bytes 9-5/20",
            "bytes 0-20/20",
            "items 0-1/2",
            "bytes 0-/2",
            "bytes 0-18446744073709551615/*",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_retry_after() {
        let now = httpdate::parse_http_date("Tue, 29 Dec 2026 10:00:00 GMT").unwrap();
        let read = |value| retry_after(value, now).map(|wait| wait.as_secs());
        assert_eq!(read("120"), Some(120));
        assert_eq!(read("Tue, 29 Dec 2026 10:01:00 GMT"), Some(60));
        assert_eq!(read("Tue, 29 Dec 2026 09:00:00 GMT"), Some(0));
        assert_eq!(read("soon"), None);
    }

    #[test]
    fn errors_never_contain_the_link() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let question = Question {
            // Nothing listens on port 1.
            url: parse_link("http://127.0.0.1:1/secret?token=abc").unwrap(),
            visitor: &Visitor::default(),
            page_url: None,
            range: None,
            if_range: None,
        };
        let client = client(Duration::from_secs(1)).unwrap();
        let answer = runtime.block_on(ask(&client, question, Duration::from_secs(5)));
        let Err(Refusal::Temporary(message)) = answer else {
            panic!("expected a temporary failure");
        };
        assert!(
            !message.contains("secret") && !message.contains("abc"),
            "{message}"
        );
    }
}
