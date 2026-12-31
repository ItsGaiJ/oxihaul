//! The programs that do the work: yt-dlp, FFmpeg and a JavaScript engine.
//!
//! Each one is downloaded from its official releases when the user asks, and
//! only runs if its checksum is the published one.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use oxihaul_platform::{HelperFile, helper_files};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use crate::github;

const LARGEST_ARCHIVE: u64 = 500 << 20;
/// More than this can't come from one of these archives.
const LARGEST_UNPACKED: u64 = 2 << 30;
/// How the names of unfinished folders begin.
const UNFINISHED: &str = "new-";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Helper {
    /// Knows the video sites.
    YtDlp,
    /// Joins and converts video and audio.
    Ffmpeg,
    /// Runs the JavaScript that some sites use to protect their links. Optional.
    Deno,
}

/// How a project publishes its checksums.
enum Sums {
    /// One list for all files.
    List(&'static str),
    /// One more file for each file.
    Next(&'static str),
}

impl Helper {
    pub const ALL: [Self; 3] = [Self::YtDlp, Self::Ffmpeg, Self::Deno];

    fn name(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "ffmpeg",
            Self::Deno => "deno",
        }
    }

    /// Where its releases are, on GitHub. FFmpeg itself publishes no programs.
    /// These are the builds that yt-dlp's own project makes and recommends.
    fn project(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp/yt-dlp",
            Self::Ffmpeg => "yt-dlp/FFmpeg-Builds",
            Self::Deno => "denoland/deno",
        }
    }

    fn sums(self) -> Sums {
        match self {
            Self::YtDlp => Sums::List("SHA2-256SUMS"),
            Self::Ffmpeg => Sums::List("checksums.sha256"),
            Self::Deno => Sums::Next(".sha256sum"),
        }
    }

    /// The file to download for this computer.
    pub fn file(self) -> Option<HelperFile> {
        let files = helper_files();
        match self {
            Self::YtDlp => files.yt_dlp,
            Self::Ffmpeg => files.ffmpeg,
            Self::Deno => files.deno,
        }
    }

    /// The name of its file, also where no official version has one.
    pub fn program(self) -> &'static str {
        self.file().map_or(self.name(), |file| file.program)
    }

    /// Where a file from the archive goes, or `None` to leave it out.
    fn keeps(self, path: &Path) -> Option<PathBuf> {
        if self != Self::Ffmpeg {
            return Some(path.to_path_buf());
        }
        // The archive also has manuals, headers and a player.
        let folder = path.parent()?;
        let name = path.file_name()?.to_str()?;
        (folder.ends_with("bin") && !name.starts_with("ffplay")).then(|| name.into())
    }
}

/// A program that is ready to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub program: PathBuf,
    /// `None` for one that the user installed.
    pub version: Option<String>,
}

/// What is recorded about a downloaded program.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    folder: String,
    version: String,
    checksum: String,
}

/// The newest version of a program.
struct Published {
    tag: String,
    /// Where its archive is.
    link: String,
    /// The checksum of that.
    wanted: String,
}

/// The programs in the data folder.
#[derive(Clone, Debug)]
pub struct Helpers {
    folder: PathBuf,
    /// Development builds can use a server of their own.
    github: String,
    test: bool,
}

impl Helpers {
    pub fn new(data_dir: &Path) -> Self {
        if cfg!(debug_assertions)
            && let Ok(server) = std::env::var("OXIHAUL_TEST_HELPERS")
        {
            return Self::with_server(data_dir, &server);
        }
        Self {
            folder: data_dir.join("helpers"),
            github: "https://github.com".into(),
            test: false,
        }
    }

    pub(crate) fn with_server(data_dir: &Path, server: &str) -> Self {
        Self {
            folder: data_dir.join("helpers"),
            github: server.into(),
            test: true,
        }
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    /// Looks for a program: first Oxihaul's own copy, then one that the user
    /// installed.
    pub fn find(&self, helper: Helper) -> Option<Found> {
        self.own(helper).or_else(|| {
            oxihaul_platform::installed(helper.name()).map(|program| Found {
                program,
                version: None,
            })
        })
    }

    fn own(&self, helper: Helper) -> Option<Found> {
        let record = self.record(helper)?;
        let program = self.folder.join(record.folder).join(helper.program());
        program.is_file().then_some(Found {
            program,
            version: Some(record.version),
        })
    }

    fn record_path(&self, helper: Helper) -> PathBuf {
        self.folder.join(format!("{}.json", helper.name()))
    }

    fn record(&self, helper: Helper) -> Option<Record> {
        let text = fs::read_to_string(self.record_path(helper)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Whether a newer version than Oxihaul's own copy is published.
    pub async fn has_newer(&self, helper: Helper) -> Result<bool, String> {
        let (Some(file), Some(record), Some(_)) =
            (helper.file(), self.record(helper), self.own(helper))
        else {
            return Ok(false);
        };
        let client = github::client(self.test)?;
        let published = self.published(&client, helper, file.archive).await?;
        Ok(published.wanted != record.checksum)
    }

    /// Finds the newest version, without downloading it.
    async fn published(
        &self,
        client: &Client,
        helper: Helper,
        archive: &str,
    ) -> Result<Published, String> {
        let project = format!("{}/{}/releases", self.github, helper.project());
        let tag = match helper {
            // The only release, whose files are replaced every day.
            Helper::Ffmpeg => "latest".to_owned(),
            _ => newest(client, &project).await?,
        };
        let link = |name: &str| format!("{project}/download/{tag}/{name}");
        let wanted = match helper.sums() {
            Sums::List(list) => {
                let list = github::open(client, &link(list)).await?;
                github::checksum(&github::text(list).await?, archive)
            }
            Sums::Next(ending) => {
                let sum = github::open(client, &link(&format!("{archive}{ending}"))).await?;
                github::only_checksum(&github::text(sum).await?)
            }
        }
        .ok_or_else(github::nonsense)?;
        Ok(Published {
            link: link(archive),
            tag,
            wanted,
        })
    }

    /// Downloads the newest version. Does nothing if it's already here. `show`
    /// hears how many bytes there are, and how many there will be.
    pub async fn get(
        &self,
        helper: Helper,
        show: impl FnMut(u64, Option<u64>),
    ) -> Result<(), String> {
        let file = helper
            .file()
            .ok_or("There is no official version for this system.")?;
        let client = github::client(self.test)?;
        let Published { tag, link, wanted } = self.published(&client, helper, file.archive).await?;
        let same = self
            .record(helper)
            .is_some_and(|record| record.checksum == wanted);
        if same && self.own(helper).is_some() {
            return Ok(());
        }

        fs::create_dir_all(&self.folder).map_err(github::on_disk)?;
        // Deleted again however this ends.
        let work = tempfile::Builder::new()
            .prefix(UNFINISHED)
            .tempdir_in(&self.folder)
            .map_err(github::on_disk)?;
        let archive = work.path().join("archive");
        let answer = github::open(&client, &link).await?;
        let sum = github::save(answer, &archive, LARGEST_ARCHIVE, show).await?;
        if sum != wanted {
            return Err("The program arrived damaged, so it wasn't used.".into());
        }
        let unpacked = work.path().join("files");
        let target = unpacked.clone();
        spawn_blocking(move || unpack(helper, &archive, file.archive, &target))
            .await
            .map_err(|_| github::nonsense())?
            .map_err(|error| format!("The program can't be unpacked: {error}"))?;
        let version = match helper {
            Helper::Ffmpeg => jiff::ZonedDateTime::now().date().to_string(),
            _ => tag,
        };
        let helpers = self.clone();
        spawn_blocking(move || helpers.put(helper, &unpacked, &version, &wanted))
            .await
            .map_err(|_| github::nonsense())?
            .map_err(github::on_disk)
    }

    /// Takes over a folder with an unpacked program, which must be on the same
    /// disk. Copies in use stay until [`Self::clean_up`].
    pub fn put(
        &self,
        helper: Helper,
        unpacked: &Path,
        version: &str,
        checksum: &str,
    ) -> io::Result<()> {
        let name = helper.program();
        let program = unpacked.join(name);
        if !program.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the program isn't in its archive",
            ));
        }
        for name in [name, &name.replace("ffmpeg", "ffprobe")] {
            let program = unpacked.join(name);
            if program.is_file() {
                oxihaul_platform::make_executable(&program)?;
            }
        }
        // Never the name of a folder that may be in use.
        let start = &checksum[..checksum.len().min(8)];
        let mut folder = format!("{}-{version}-{start}", helper.name());
        while self.folder.join(&folder).exists() {
            folder.push('x');
        }
        move_folder(unpacked, &self.folder.join(&folder))?;
        let record = Record {
            folder,
            version: version.into(),
            checksum: checksum.into(),
        };
        let path = self.record_path(helper);
        let new = path.with_extension("new");
        fs::write(&new, serde_json::to_string(&record)?)?;
        File::options().write(true).open(&new)?.sync_all()?;
        fs::rename(new, path)
    }

    /// Deletes old versions and what a crash left behind. Only call this when
    /// nothing runs or is downloaded.
    pub fn clean_up(&self) {
        let used: Vec<String> = Helper::ALL
            .into_iter()
            .filter_map(|helper| Some(self.record(helper)?.folder))
            .collect();
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = name.starts_with(UNFINISHED)
                || Helper::ALL
                    .into_iter()
                    .any(|helper| name.starts_with(&format!("{}-", helper.name())));
            if ours
                && !used.contains(&name)
                && let Err(error) = fs::remove_dir_all(entry.path())
            {
                tracing::warn!(%error, "an old helper program is still there");
            }
        }
    }
}

/// Virus scanners often hold on to new programs for a moment.
fn move_folder(from: &Path, to: &Path) -> io::Result<()> {
    for _ in 0..30 {
        match fs::rename(from, to) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
    fs::rename(from, to)
}

/// The newest version. `/latest` leads to its page, so no list has to be read.
async fn newest(client: &Client, project: &str) -> Result<String, String> {
    let page = github::open(client, &format!("{project}/latest")).await?;
    let tag = page
        .url()
        .path()
        .rsplit_once("/releases/tag/")
        .map(|(_, tag)| tag)
        .ok_or_else(github::nonsense)?;
    // It becomes part of links and of a folder's name.
    let good = (1..40).contains(&tag.len())
        && tag.starts_with(|c: char| c.is_ascii_alphanumeric())
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    good.then(|| tag.to_owned()).ok_or_else(github::nonsense)
}

fn unpack(helper: Helper, archive: &Path, name: &str, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    let file = io::BufReader::new(File::open(archive)?);
    let mut left = LARGEST_UNPACKED;
    if name.ends_with(".zip") {
        let mut archive = zip::ZipArchive::new(file)?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            if !entry.is_file() {
                continue;
            }
            // Names that lead out of the folder are an error.
            let path = entry.enclosed_name().ok_or(io::ErrorKind::InvalidData)?;
            if let Some(path) = helper.keeps(&path) {
                write(&mut entry, &target.join(path), &mut left)?;
            }
        }
    } else {
        let mut archive = tar::Archive::new(lzma_rust2::XzReader::new(file, true));
        for entry in archive.entries()? {
            let mut entry = entry?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry.path()?.into_owned();
            if let Some(path) = helper.keeps(&path) {
                let plain = path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)));
                if !plain {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                write(&mut entry, &target.join(path), &mut left)?;
            }
        }
    }
    Ok(())
}

fn write(from: &mut impl io::Read, to: &Path, left: &mut u64) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = File::options().write(true).create_new(true).open(to)?;
    let written = io::copy(&mut io::Read::take(from, *left + 1), &mut file)?;
    *left = left
        .checked_sub(written)
        .ok_or(io::ErrorKind::FileTooLarge)?;
    Ok(())
}
