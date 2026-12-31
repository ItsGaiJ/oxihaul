//! Downloads release files from GitHub and works out their checksums.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use sha2::{Digest, Sha256};

/// A longer answer than this can't be right.
const LONGEST_TEXT: usize = 1 << 20;
/// Longest silence from a server.
const PATIENCE: Duration = Duration::from_secs(30);

/// A client that never leaves GitHub, unless this is a test.
pub fn client(test: bool) -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("Oxihaul/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(PATIENCE)
        .read_timeout(PATIENCE)
        .referer(false)
        .redirect(Policy::custom(move |attempt| {
            if attempt.previous().len() > 5 || !(test || is_github(attempt.url())) {
                attempt.error("it leads somewhere else")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(describe)
}

/// GitHub sends downloads on to its own file servers.
pub fn is_github(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    url.scheme() == "https"
        && (host == "github.com"
            || host == "api.github.com"
            || host.ends_with(".githubusercontent.com"))
}

/// Asks for a link. `Err` also when the server refuses.
pub async fn open(client: &Client, link: &str) -> Result<Response, String> {
    accepted(client.get(link).send().await.map_err(describe)?)
}

pub fn accepted(answer: Response) -> Result<Response, String> {
    if answer.status().is_success() {
        Ok(answer)
    } else {
        Err(format!("The server answered {}.", answer.status()))
    }
}

pub async fn text(mut answer: Response) -> Result<String, String> {
    let mut data = Vec::new();
    while let Some(piece) = answer.chunk().await.map_err(describe)? {
        data.extend_from_slice(&piece);
        if data.len() > LONGEST_TEXT {
            return Err(nonsense());
        }
    }
    String::from_utf8(data).map_err(|_| nonsense())
}

/// Writes an answer to a file and returns its SHA-256. `show` hears how many
/// bytes there are, and how many there will be.
pub async fn save(
    mut answer: Response,
    path: &Path,
    largest: u64,
    mut show: impl FnMut(u64, Option<u64>),
) -> Result<String, String> {
    let size = answer.content_length();
    let mut file = File::create(path).map_err(on_disk)?;
    let mut hash = Sha256::new();
    let mut received = 0;
    while let Some(piece) = answer.chunk().await.map_err(describe)? {
        received += piece.len() as u64;
        if received > largest {
            return Err(nonsense());
        }
        hash.update(&piece);
        file.write_all(&piece).map_err(on_disk)?;
        show(received, size);
    }
    file.sync_all().map_err(on_disk)?;
    Ok(in_hex(&hash.finalize()))
}

/// Finds a file's SHA-256 in a list like that of `sha256sum`.
pub fn checksum(list: &str, name: &str) -> Option<String> {
    let sum = list.lines().find_map(|line| {
        let (sum, file) = line.split_once(' ')?;
        (file.trim_start_matches([' ', '*']) == name).then_some(sum)
    })?;
    is_sum(sum).then(|| sum.to_ascii_lowercase())
}

/// Finds the only SHA-256 in a text that is about one file.
pub fn only_checksum(text: &str) -> Option<String> {
    let mut sums = text.split_whitespace().filter(|word| is_sum(word));
    let sum = sums.next()?;
    sums.next().is_none().then(|| sum.to_ascii_lowercase())
}

fn is_sum(word: &str) -> bool {
    word.len() == 64 && word.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn in_hex(sum: &[u8]) -> String {
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn nonsense() -> String {
    "The server's answer makes no sense.".into()
}

pub fn on_disk(error: std::io::Error) -> String {
    format!("The file can't be written: {error}")
}

pub fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut last: &dyn std::error::Error = &error;
    while let Some(cause) = last.source() {
        last = cause;
    }
    format!("The server can't be reached: {last}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_checksum_of_the_right_file() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = format!("{a}  x-setup.exe.old\n{b} *x-setup.exe\nshort  y\n");
        assert_eq!(checksum(&list, "x-setup.exe"), Some("b".repeat(64)));
        assert_eq!(checksum(&list, "setup.exe"), None);
        assert_eq!(checksum(&list, "y"), None);
    }

    #[test]
    fn finds_the_only_checksum() {
        let sum = "A".repeat(64);
        // Deno writes the one for Windows with PowerShell.
        let windows = format!("\r\nAlgorithm : SHA256\r\nHash      : {sum}\r\nPath      : a\r\n");
        assert_eq!(only_checksum(&windows), Some("a".repeat(64)));
        let other = format!("{sum}  deno.zip\n");
        assert_eq!(only_checksum(&other), Some("a".repeat(64)));
        assert_eq!(only_checksum(&other.repeat(2)), None);
        assert_eq!(only_checksum("nothing"), None);
    }

    #[test]
    fn only_github_is_asked() {
        let allowed = |link: &str| is_github(&Url::parse(link).unwrap());
        for link in [
            "https://github.com/a",
            "https://api.github.com/a",
            "https://release-assets.githubusercontent.com/a",
        ] {
            assert!(allowed(link), "{link}");
        }
        for link in [
            "http://github.com/a",
            "https://github.com.example.com/a",
            "https://example.com/githubusercontent.com",
            "https://evilgithubusercontent.com/",
        ] {
            assert!(!allowed(link), "{link}");
        }
    }
}
