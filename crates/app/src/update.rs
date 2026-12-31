//! Looks for a newer Oxihaul and downloads it. Only when the user asks.
//!
//! Every link is made here from the version alone, never taken from an answer.

use std::fs;
use std::path::{Path, PathBuf};

use oxihaul_media::github;
use reqwest::StatusCode;

pub const NEWS: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");
const LATEST: &str = "https://api.github.com/repos/ItsGaiJ/oxihaul/releases/latest";
const FILES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/download");
/// Lists the SHA-256 of each file of a release.
const SUMS: &str = "SHA256SUMS.txt";
/// The folder for the new version, in the data folder.
const FOLDER: &str = "update";

/// A larger file can't be right.
const LARGEST_FILE: u64 = 300 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self(0, 0, 0))
    }

    /// Reads `1.2.3`, and nothing else.
    fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|part| {
            let plain = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            plain.then(|| part.parse().ok()).flatten()
        });
        let version = Self(numbers.next()??, numbers.next()??, numbers.next()??);
        numbers.next().is_none().then_some(version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Where releases are. Development builds can use a server of their own, to try
/// an update.
struct Places {
    latest: String,
    files: String,
    test: bool,
}

impl Places {
    fn new() -> Self {
        if cfg!(debug_assertions)
            && let Ok(server) = std::env::var("OXIHAUL_TEST_UPDATES")
        {
            return Self::test(server);
        }
        Self {
            latest: LATEST.into(),
            files: FILES.into(),
            test: false,
        }
    }

    fn test(server: String) -> Self {
        Self {
            latest: format!("{server}/latest"),
            files: server,
            test: true,
        }
    }
}

/// The newest published version. `None` if there is none yet.
pub async fn latest() -> Result<Option<Version>, String> {
    latest_at(&Places::new()).await
}

async fn latest_at(places: &Places) -> Result<Option<Version>, String> {
    let client = github::client(places.test)?;
    let answer = client.get(&places.latest).send().await;
    let answer = answer.map_err(github::describe)?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let text = github::text(github::accepted(answer)?).await?;
    let release: serde_json::Value = serde_json::from_str(&text).map_err(|_| github::nonsense())?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    Version::parse(tag).map(Some).ok_or_else(github::nonsense)
}

/// Downloads the installer of a version and checks it. `ending` is how its name
/// ends, and `show` hears how much is there, from 0 to 1.
pub async fn download(
    data_dir: &Path,
    version: Version,
    ending: &str,
    show: impl FnMut(f32),
) -> Result<PathBuf, String> {
    download_from(&Places::new(), data_dir, version, ending, show).await
}

async fn download_from(
    places: &Places,
    data_dir: &Path,
    version: Version,
    ending: &str,
    mut show: impl FnMut(f32),
) -> Result<PathBuf, String> {
    let client = github::client(places.test)?;
    let name = format!("oxihaul-{version}-{ending}");
    let link = |file: &str| format!("{}/{version}/{file}", places.files);

    let sums = github::open(&client, &link(SUMS)).await?;
    let wanted = github::checksum(&github::text(sums).await?, &name);
    let wanted = wanted.ok_or_else(github::nonsense)?;

    let answer = github::open(&client, &link(&name)).await?;
    let folder = data_dir.join(FOLDER);
    let path = folder.join(&name);
    fs::create_dir_all(&folder).map_err(github::on_disk)?;
    let found = github::save(answer, &path, LARGEST_FILE, |received, size| {
        if let Some(size) = size.filter(|size| *size > 0) {
            show((received as f64 / size as f64) as f32);
        }
    })
    .await?;
    if found != wanted {
        let _ = fs::remove_file(&path);
        return Err("The new version arrived damaged, so it wasn't used.".into());
    }
    Ok(path)
}

/// Deletes the installer of an update that is done.
pub fn clean_up(data_dir: &Path) {
    // It may still be running. Then the next start deletes it.
    let _ = fs::remove_dir_all(data_dir.join(FOLDER));
}

#[cfg(test)]
mod tests {
    use oxihaul_test_server::{Behaviour, TestServer};
    use reqwest::Url;

    use super::*;

    #[test]
    fn versions_are_compared_by_number() {
        let read = |text| Version::parse(text).unwrap();
        assert!(read("0.10.0") > read("0.9.9"));
        assert!(read("1.0.0") > read("0.99.0"));
        assert_eq!(read("1.2.3").to_string(), "1.2.3");
        for bad in [
            "",
            "1.2",
            "v1.2.3",
            "1.2.3.4",
            "1.2.+3",
            "1.2.3-beta",
            "1..3",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::current() > read("0.0.0"));
    }

    #[tokio::test]
    async fn a_new_version_is_used_only_if_it_arrives_whole() {
        let server = TestServer::start().await;
        let places = Places::test(server.url("").trim_end_matches('/').into());
        assert_eq!(latest_at(&places).await, Ok(None), "nothing is published");
        server.add("/latest", Behaviour::page("{\"tag_name\": \"latest\"}"));
        assert!(latest_at(&places).await.is_err());
        server.add("/latest", Behaviour::page("{\"tag_name\": \"9.1.0\"}"));
        let version = latest_at(&places).await.unwrap().unwrap();
        assert!(version > Version::current());

        let dir = tempfile::tempdir().unwrap();
        let get = || download_from(&places, dir.path(), version, "setup.exe", |_| {});
        assert!(get().await.is_err(), "there is no list of checksums");
        let file = Behaviour::new(1000);
        server.add("/9.1.0/oxihaul-9.1.0-setup.exe", file.clone());
        let list = |sum: String| Behaviour::page(format!("{sum}  oxihaul-9.1.0-setup.exe\n"));
        server.add("/9.1.0/SHA256SUMS.txt", list("0".repeat(64)));
        assert!(get().await.is_err(), "the checksum is another one");
        let left = fs::read_dir(dir.path().join(FOLDER)).unwrap().count();
        assert_eq!(left, 0);

        let data = file.read(0, 1000);
        let sum = file.sha256();
        server.add("/9.1.0/SHA256SUMS.txt", list(sum));
        let path = get().await.unwrap();
        assert!(fs::read(path).unwrap() == data);
        clean_up(dir.path());
        assert!(!dir.path().join(FOLDER).exists());
    }

    #[test]
    fn only_github_is_asked() {
        for link in [LATEST, FILES, NEWS] {
            assert!(github::is_github(&Url::parse(link).unwrap()), "{link}");
        }
        assert!(
            LATEST.contains(
                env!("CARGO_PKG_REPOSITORY")
                    .strip_prefix("https://github.com/")
                    .unwrap()
            )
        );
    }
}
