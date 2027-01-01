//! A download server for tests that misbehaves on purpose.
//!
//! Files hold made-up data that depends only on a seed, so a huge file needs no
//! memory or disk space and every byte can be checked.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, sleep_until};

const CHUNK: u64 = 16 * 1024;

/// One file and how the server behaves when asked for it.
#[derive(Clone, Debug)]
pub struct Behaviour {
    /// Decides the contents. A different seed is a different file.
    pub seed: u64,
    pub size: u64,
    /// Answer range requests. Without this, every answer is the whole file.
    pub ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_disposition: Option<String>,
    pub content_type: Option<String>,
    /// Send this instead of made-up data. Its length must be `size`.
    pub contents: Option<Arc<Vec<u8>>>,
    /// Answer with `403` unless the request has this `Cookie` header.
    pub needs_cookie: Option<String>,
    /// Sent as `Set-Cookie`.
    pub set_cookie: Option<String>,
    /// Close the connection after this many body bytes.
    pub drop_after: Option<u64>,
    /// How many more connections to drop.
    pub drops_left: u32,
    /// Bytes per second for each connection.
    pub speed: Option<u64>,
    /// Refuse requests beyond this many at the same time.
    pub max_connections: Option<usize>,
    /// Status for refused requests: `429` or `503`.
    pub busy_status: u16,
    /// `Retry-After` for refused requests.
    pub retry_after: Option<String>,
    /// Refuse this many requests, whatever the number of connections.
    pub busy_left: u32,
    /// Answer every request with this error, as for an expired link.
    pub expired: Option<u16>,
    /// Turn into an expired link after this many more requests.
    pub requests_left: Option<u32>,
    /// Claim this size instead of the real one.
    pub claimed_size: Option<u64>,
    /// Leave out `Content-Length` and send the body in chunks.
    pub hide_size: bool,
    /// Answer range requests without saying how large the whole file is.
    pub hide_total: bool,
    /// Redirect to this link instead of answering.
    pub redirect: Option<String>,
    /// Answer `405` to `HEAD`, as some servers do.
    pub refuses_head: bool,
    /// Close the connection without a word where `busy_status` would be the answer.
    pub hangs_up: bool,
    /// Accept the request, then never answer.
    pub silent: bool,
}

impl Behaviour {
    pub fn new(size: u64) -> Self {
        Self {
            seed: 1,
            size,
            ranges: true,
            etag: Some("\"v1\"".into()),
            last_modified: Some("Tue, 01 Dec 2026 10:00:00 GMT".into()),
            content_disposition: None,
            content_type: None,
            contents: None,
            needs_cookie: None,
            set_cookie: None,
            drop_after: None,
            drops_left: u32::MAX,
            speed: None,
            max_connections: None,
            busy_status: 429,
            retry_after: None,
            busy_left: 0,
            expired: None,
            requests_left: None,
            claimed_size: None,
            hide_size: false,
            hide_total: false,
            redirect: None,
            refuses_head: false,
            hangs_up: false,
            silent: false,
        }
    }

    /// A page to show in a browser.
    pub fn page(html: impl Into<String>) -> Self {
        Self {
            content_type: Some("text/html; charset=utf-8".into()),
            etag: None,
            last_modified: None,
            ..Self::contents(html.into())
        }
    }

    /// A file with these bytes.
    pub fn contents(bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        Self {
            size: bytes.len() as u64,
            contents: Some(Arc::new(bytes)),
            ..Self::new(0)
        }
    }

    /// The file's bytes from `offset`.
    pub fn read(&self, offset: u64, length: usize) -> Vec<u8> {
        if let Some(contents) = &self.contents {
            let start = offset as usize;
            return contents[start..start + length].to_vec();
        }
        let first = offset / 8;
        let skip = (offset % 8) as usize;
        let words = (skip + length).div_ceil(8) as u64;
        let mut data = Vec::with_capacity(words as usize * 8);
        for index in first..first + words {
            data.extend_from_slice(&mix(self.seed, index).to_le_bytes());
        }
        data.truncate(skip + length);
        data.drain(..skip);
        data
    }

    pub fn sha256(&self) -> String {
        let mut hash = Sha256::new();
        let mut offset = 0;
        while offset < self.size {
            let length = (self.size - offset).min(1 << 20);
            hash.update(self.read(offset, length as usize));
            offset += length;
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// SplitMix64: fast, and every position gives an unrelated value.
fn mix(seed: u64, index: u64) -> u64 {
    let mut z = seed
        .wrapping_mul(0xD6E8_FEB8_6659_FD93)
        .wrapping_add(index.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub struct Request {
    pub at: std::time::Instant,
    pub method: String,
    pub headers: HashMap<String, String>,
    /// Status the server answered with, or 0 for no answer.
    pub status: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub requests: Vec<Request>,
    pub active: usize,
    pub most_active: usize,
    pub bytes_sent: u64,
}

struct Entry {
    behaviour: Behaviour,
    stats: Stats,
}

type Files = Arc<Mutex<HashMap<String, Entry>>>;

pub struct TestServer {
    address: SocketAddr,
    files: Files,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    /// Starts on a free port on this computer.
    pub async fn start() -> Self {
        Self::start_on(0)
            .await
            .expect("the test server can't start")
    }

    pub async fn start_on(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let address = listener.local_addr()?;
        let files = Files::default();
        let shared = files.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let files = shared.clone();
                tokio::spawn(async move {
                    // A client that hangs up is normal here.
                    let _ = serve(stream, &files).await;
                });
            }
        });
        Ok(Self {
            address,
            files,
            task,
        })
    }

    /// Adds or replaces a file and returns its link.
    pub fn add(&self, path: &str, behaviour: Behaviour) -> String {
        let entry = Entry {
            behaviour,
            stats: Stats::default(),
        };
        self.files.lock().unwrap().insert(path.to_owned(), entry);
        self.url(path)
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Changes a file's behaviour, also for connections already open.
    pub fn change(&self, path: &str, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.files.lock().unwrap().get_mut(path).unwrap().behaviour);
    }

    pub fn behaviour(&self, path: &str) -> Behaviour {
        self.files.lock().unwrap()[path].behaviour.clone()
    }

    pub fn stats(&self, path: &str) -> Stats {
        self.files.lock().unwrap()[path].stats.clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Counts a connection as active for as long as it lives.
struct Active<'a> {
    files: &'a Files,
    path: &'a str,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.files.lock().unwrap().get_mut(self.path) {
            entry.stats.active = entry.stats.active.saturating_sub(1);
        }
    }
}

async fn serve(mut stream: TcpStream, files: &Files) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut waiting = Vec::new();
    while let Some(request) = read_request(&mut stream, &mut waiting).await? {
        if !answer(&mut stream, files, request).await? {
            break;
        }
    }
    Ok(())
}

/// A request that was just read.
struct Asked {
    method: String,
    path: String,
    /// The path and what follows the question mark.
    target: String,
    headers: HashMap<String, String>,
}

async fn read_request(stream: &mut TcpStream, waiting: &mut Vec<u8>) -> io::Result<Option<Asked>> {
    let end = loop {
        if let Some(end) = waiting.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if waiting.len() > 64 * 1024 || stream.read_buf(waiting).await? == 0 {
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&waiting[..end]).into_owned();
    waiting.drain(..end + 4);
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_owned();
    let target = first.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/").to_owned();
    let target = target.to_owned();
    let headers: HashMap<_, _> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    // Forms send a body, which doesn't matter here.
    let body = headers
        .get("content-length")
        .and_then(|length: &String| length.parse().ok())
        .unwrap_or(0);
    while waiting.len() < body {
        if stream.read_buf(waiting).await? == 0 {
            return Ok(None);
        }
    }
    waiting.drain(..body);
    Ok(Some(Asked {
        method,
        path,
        target,
        headers,
    }))
}

/// What to send, decided while the file list is locked.
struct Plan {
    status: u16,
    head: String,
    behaviour: Option<Behaviour>,
    start: u64,
    end: u64,
}

fn plan(entry: &mut Entry, method: &str, headers: &HashMap<String, String>) -> Plan {
    let file = &mut entry.behaviour;
    let empty = |status: u16, extra: String| Plan {
        status,
        head: format!("Content-Length: 0\r\n{extra}"),
        behaviour: None,
        start: 0,
        end: 0,
    };

    if let Some(left) = &mut file.requests_left {
        if *left == 0 {
            return empty(file.expired.unwrap_or(410), String::new());
        }
        *left -= 1;
    } else if let Some(status) = file.expired {
        return empty(status, String::new());
    }
    if file.refuses_head && method == "HEAD" {
        return empty(405, String::new());
    }
    if let Some(target) = &file.redirect {
        return empty(302, format!("Location: {target}\r\n"));
    }
    if let Some(cookie) = &file.needs_cookie
        && headers.get("cookie") != Some(cookie)
    {
        return empty(403, String::new());
    }
    let crowded = file
        .max_connections
        .is_some_and(|most| entry.stats.active > most);
    if crowded || file.busy_left > 0 {
        file.busy_left = file.busy_left.saturating_sub(1);
        let wait = match &file.retry_after {
            Some(value) => format!("Retry-After: {value}\r\n"),
            None => String::new(),
        };
        let status = if file.hangs_up { 0 } else { file.busy_status };
        return empty(status, wait);
    }

    let claimed = file.claimed_size.unwrap_or(file.size);
    let mut head = String::new();
    for (name, value) in [
        ("ETag", &file.etag),
        ("Last-Modified", &file.last_modified),
        ("Content-Disposition", &file.content_disposition),
        ("Content-Type", &file.content_type),
        ("Set-Cookie", &file.set_cookie),
    ] {
        if let Some(value) = value {
            head += &format!("{name}: {value}\r\n");
        }
    }
    // A weak ETag never matches If-Range.
    let same = headers.get("if-range").is_none_or(|value| {
        (Some(value) == file.etag.as_ref() && !value.starts_with("W/"))
            || Some(value) == file.last_modified.as_ref()
    });
    let range = headers
        .get("range")
        .filter(|_| file.ranges && same)
        .and_then(|value| value.strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, end)| {
            let last = claimed.saturating_sub(1);
            Some((start.parse::<u64>().ok()?, end.parse().unwrap_or(last)))
        });
    let (status, start, end) = match range {
        Some((start, _)) if start >= claimed => {
            return empty(416, format!("Content-Range: bytes */{claimed}\r\n"));
        }
        Some((start, last)) => {
            let last = last.min(claimed - 1);
            let total = if file.hide_total {
                "*".into()
            } else {
                claimed.to_string()
            };
            head += &format!("Content-Range: bytes {start}-{last}/{total}\r\n");
            (206, start, last + 1)
        }
        None => (200, 0, claimed),
    };
    if file.ranges {
        head += "Accept-Ranges: bytes\r\n";
    }
    if file.hide_size {
        head += "Transfer-Encoding: chunked\r\n";
    } else {
        head += &format!("Content-Length: {}\r\n", end - start);
    }
    Plan {
        status,
        head,
        behaviour: Some(file.clone()),
        start,
        end,
    }
}

/// Decides on an answer and counts the request. `None` means there's no such file.
fn accept<'a>(files: &'a Files, asked: &'a Asked) -> Option<(Plan, bool, Active<'a>)> {
    let mut files_now = files.lock().unwrap();
    let path = asked.path.as_str();
    let entry = files_now.get_mut(path)?;
    entry.stats.active += 1;
    let silent = entry.behaviour.silent;
    let plan = plan(entry, &asked.method, &asked.headers);
    if plan.behaviour.is_some() {
        entry.stats.most_active = entry.stats.most_active.max(entry.stats.active);
    }
    entry.stats.requests.push(Request {
        at: std::time::Instant::now(),
        method: asked.method.clone(),
        headers: asked.headers.clone(),
        status: if silent { 0 } else { plan.status },
    });
    Some((plan, silent, Active { files, path }))
}

/// Returns whether the connection can take another request.
async fn answer(stream: &mut TcpStream, files: &Files, mut asked: Asked) -> io::Result<bool> {
    // Mostly, what follows the question mark doesn't matter.
    if files.lock().unwrap().contains_key(&asked.target) {
        asked.path = asked.target.clone();
    }
    let path = asked.path.as_str();
    let Some((plan, silent, _active)) = accept(files, &asked) else {
        let reply = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
        stream.write_all(reply).await?;
        return Ok(true);
    };
    if plan.status == 0 {
        return Ok(false);
    }
    if silent {
        // Wait for the client to give up.
        let _ = stream.read(&mut [0; 1]).await;
        return Ok(false);
    }

    let head = format!("HTTP/1.1 {} Test\r\n{}\r\n", plan.status, plan.head);
    stream.write_all(head.as_bytes()).await?;
    let Some(file) = plan.behaviour else {
        return Ok(true);
    };
    if asked.method == "HEAD" {
        return Ok(true);
    }

    let mut offset = plan.start;
    let mut next = Instant::now();
    while offset < plan.end {
        // Read the behaviour again, so tests can change it halfway.
        let (speed, drop_now, limit) = {
            let mut files_now = files.lock().unwrap();
            let Some(entry) = files_now.get_mut(path) else {
                return Ok(false);
            };
            let now = &mut entry.behaviour;
            let left = match now.drop_after {
                Some(after) if now.drops_left > 0 => after.saturating_sub(offset - plan.start),
                _ => u64::MAX,
            };
            if left == 0 {
                now.drops_left -= 1;
            }
            (now.speed, left == 0, left)
        };
        // A server that lies about the size runs out of data.
        if drop_now || offset >= file.size {
            return Ok(false);
        }
        let length = CHUNK
            .min(plan.end - offset)
            .min(file.size - offset)
            .min(limit);
        if let Some(speed) = speed {
            sleep_until(next).await;
            // Timers are often late. Catch up on the next chunks, within limits.
            let earliest = Instant::now() - Duration::from_millis(100);
            next = next.max(earliest) + Duration::from_secs_f64(length as f64 / speed as f64);
        }
        let data = file.read(offset, length as usize);
        if file.hide_size {
            let size = format!("{length:x}\r\n");
            stream.write_all(size.as_bytes()).await?;
        }
        stream.write_all(&data).await?;
        if file.hide_size {
            stream.write_all(b"\r\n").await?;
        }
        offset += length;
        if let Some(entry) = files.lock().unwrap().get_mut(path) {
            entry.stats.bytes_sent += length;
        }
    }
    if file.hide_size {
        stream.write_all(b"0\r\n\r\n").await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(server: &TestServer, path: &str, headers: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        // Keep-alive connections stay open, so stop when nothing more arrives.
        let quiet = Duration::from_millis(300);
        while let Ok(Ok(read)) = tokio::time::timeout(quiet, stream.read_buf(&mut reply)).await {
            if read == 0 {
                break;
            }
        }
        let end = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let body = reply.split_off(end + 4);
        (String::from_utf8(reply).unwrap(), body)
    }

    #[test]
    fn data_is_the_same_from_any_offset() {
        let file = Behaviour::new(100);
        let all = file.read(0, 100);
        for offset in 0..100 {
            let length = 100 - offset;
            assert_eq!(file.read(offset as u64, length), all[offset..]);
        }
        let other = Behaviour { seed: 2, ..file };
        assert_ne!(other.read(0, 100), all);
    }

    #[tokio::test]
    async fn serves_ranges_and_whole_files() {
        let server = TestServer::start().await;
        let file = Behaviour::new(50_000);
        server.add("/a", file.clone());
        let (head, body) = ask(&server, "/a", "Range: bytes=100-199\r\n").await;
        assert!(head.starts_with("HTTP/1.1 206"));
        assert!(head.contains("Content-Range: bytes 100-199/50000"));
        assert_eq!(body, file.read(100, 100));

        let (head, _) = ask(&server, "/a", "Range: bytes=50000-\r\n").await;
        assert!(head.starts_with("HTTP/1.1 416"));

        server.change("/a", |f| f.ranges = false);
        let (head, body) = ask(&server, "/a", "Range: bytes=100-199\r\n").await;
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, file.read(0, 50_000));
    }

    #[tokio::test]
    async fn if_range_notices_a_changed_file() {
        let server = TestServer::start().await;
        server.add("/a", Behaviour::new(1000));
        let headers = "Range: bytes=10-19\r\nIf-Range: \"v1\"\r\n";
        assert!(ask(&server, "/a", headers).await.0.contains(" 206 "));
        server.change("/a", |f| f.etag = Some("\"v2\"".into()));
        assert!(ask(&server, "/a", headers).await.0.contains(" 200 "));
    }

    #[tokio::test]
    async fn drops_at_the_chosen_byte() {
        let server = TestServer::start().await;
        let file = Behaviour {
            drop_after: Some(20_001),
            drops_left: 1,
            ..Behaviour::new(50_000)
        };
        server.add("/a", file);
        assert_eq!(ask(&server, "/a", "").await.1.len(), 20_001);
        assert_eq!(ask(&server, "/a", "").await.1.len(), 50_000);
    }

    #[tokio::test]
    async fn refuses_expires_and_lies() {
        let server = TestServer::start().await;
        let file = Behaviour {
            busy_left: 1,
            retry_after: Some("7".into()),
            requests_left: Some(2),
            claimed_size: Some(2000),
            ..Behaviour::new(1000)
        };
        server.add("/a", file);
        let (head, _) = ask(&server, "/a", "").await;
        assert!(head.contains(" 429 ") && head.contains("Retry-After: 7"));
        let (head, body) = ask(&server, "/a", "").await;
        assert!(head.contains("Content-Length: 2000"));
        assert_eq!(body.len(), 1000);
        assert!(ask(&server, "/a", "").await.0.contains(" 410 "));
    }

    #[tokio::test]
    async fn slows_each_connection() {
        let server = TestServer::start().await;
        let file = Behaviour {
            speed: Some(100_000),
            ..Behaviour::new(50_000)
        };
        server.add("/a", file);
        let start = Instant::now();
        ask(&server, "/a", "").await;
        assert!(start.elapsed() > Duration::from_millis(400));
    }
}
