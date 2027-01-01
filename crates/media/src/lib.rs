//! Video and audio from web pages.
//!
//! yt-dlp finds and downloads them, and FFmpeg joins and converts. Both run as
//! programs of their own, so a crash there can't hurt Oxihaul.

mod error;
mod formats;
pub mod github;
mod helpers;
mod pieces;
mod run;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use tokio::sync::{OnceCell, Semaphore, watch};
use tokio::time::{Instant, sleep, timeout};

pub use error::Error;
pub use formats::{Choice, Kind, Listing, Recipe, Then};
pub use helpers::{Found, Helper, Helpers};
pub use pieces::{Stream, StreamKind, Track};

use run::{Line, Running};

/// How long the formats of a page are remembered. The links behind them stop
/// working after a while, but only yt-dlp uses those.
const REMEMBERED: Duration = Duration::from_secs(5 * 60);
/// Longest wait for the formats of a page.
const LONGEST_LOOK: Duration = Duration::from_secs(60);
/// How long yt-dlp waits for the next page. Starting it takes longer than much of
/// its work.
const READY: Duration = Duration::from_secs(5 * 60);
/// Leaves out what YouTube offers twice, because asking for it takes a while.
const QUICK: &str = "--extractor-args=youtube:skip=hls,translated_subs";
/// Pages to look at together. Each one needs a program of its own.
const LOOKS_AT_ONCE: usize = 2;
/// Begins the lines about progress, among others that yt-dlp may write.
const MARK: &str = "oxihaul ";
/// The name of the files in a download's own folder.
const NAME: &str = "media";
/// Tells yt-dlp about a video in pieces.
const INFO: &str = "pieces.json";
/// Lists of pieces to try, of all that a page loaded.
const MOST_PLAYLISTS: usize = 4;
/// Lines to keep for the message, if it fails.
const KEPT_LINES: usize = 20;

/// Runs the helper programs. One for the whole app.
#[derive(Debug)]
pub struct Media {
    helpers: Helpers,
    looks: Semaphore,
    listings: Mutex<HashMap<Page, Remembered>>,
    ready: Arc<Mutex<Option<Ready>>>,
    fetch: watch::Sender<Fetch>,
    updates: watch::Sender<Updates>,
}

/// Where a video is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Page {
    pub url: String,
    /// The page that shows this one, if it is part of another.
    pub referer: Option<String>,
    /// The video's own link, in case nothing else is known about the page.
    pub media_url: Option<String>,
    /// What its player loaded, for a video that isn't one file.
    pub streams: Vec<Stream>,
    /// What the browser calls the page. Those streams have no name of their own.
    pub title: Option<String>,
}

#[derive(Debug)]
struct Remembered {
    at: Instant,
    listing: Arc<OnceCell<Arc<Listing>>>,
}

/// A yt-dlp that has started, and waits for a link.
#[derive(Debug)]
struct Ready {
    since: Instant,
    arguments: Vec<String>,
    running: Running,
}

/// How far the helper programs are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Fetch {
    #[default]
    Idle,
    Running {
        received: u64,
        size: u64,
    },
    Done,
    Failed(String),
}

/// What is known about newer versions of the helper programs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Updates {
    #[default]
    Unknown,
    Checking,
    /// Those that have a newer version.
    Known(Vec<Helper>),
    Failed(String),
}

/// What to download, and how.
#[derive(Clone, Copy, Debug)]
pub struct Order<'a> {
    pub link: &'a str,
    pub referer: Option<&'a str>,
    pub recipe: &'a Recipe,
    /// A folder for this download alone. What is in it already is continued.
    pub folder: &'a Path,
    pub connections: u32,
    /// Bytes per second.
    pub speed_limit: Option<u64>,
    /// Longest silence from the server.
    pub patience: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Received { bytes: u64, size: Option<u64> },
    Finishing,
}

impl Media {
    pub fn new(data_dir: &Path) -> Arc<Self> {
        Self::with(Helpers::new(data_dir))
    }

    /// Gets the helper programs from a server that takes the place of GitHub.
    /// Only for tests.
    pub fn with_server(data_dir: &Path, server: &str) -> Arc<Self> {
        Self::with(Helpers::with_server(data_dir, server))
    }

    fn with(helpers: Helpers) -> Arc<Self> {
        Arc::new(Self {
            helpers,
            looks: Semaphore::new(LOOKS_AT_ONCE),
            listings: Mutex::default(),
            ready: Arc::default(),
            fetch: watch::Sender::default(),
            updates: watch::Sender::default(),
        })
    }

    pub fn helpers(&self) -> &Helpers {
        &self.helpers
    }

    /// The programs that are missing before any video can be downloaded.
    /// `None` if this system has no official version of one that must be there.
    pub fn missing(&self) -> Option<Vec<Helper>> {
        let mut missing = Vec::new();
        if self.helpers.find(Helper::YtDlp).is_none() {
            Helper::YtDlp.file()?;
            missing.push(Helper::YtDlp);
        }
        // Without FFmpeg, there's still something to choose from.
        if self.helpers.find(Helper::Ffmpeg).is_none() && Helper::Ffmpeg.file().is_some() {
            missing.push(Helper::Ffmpeg);
        }
        Some(missing)
    }

    /// Gets the newest versions in the background, one after the other. Does
    /// nothing while that is already happening.
    pub fn fetch(self: &Arc<Self>, helpers: Vec<Helper>) -> watch::Receiver<Fetch> {
        let expected = |helper: &Helper| {
            let megabytes = helper.file().map_or(0, |file| file.megabytes);
            u64::from(megabytes) * 1_000_000
        };
        let mut size: u64 = helpers.iter().map(expected).sum();
        let started = self.fetch.send_if_modified(|fetch| {
            if matches!(fetch, Fetch::Running { .. }) {
                return false;
            }
            *fetch = Fetch::Running { received: 0, size };
            true
        });
        if !started {
            return self.fetch.subscribe();
        }
        let media = self.clone();
        tokio::spawn(async move {
            // It may be about to get a newer version.
            media.ready.lock().unwrap().take();
            let mut before = 0;
            let mut end = Fetch::Done;
            for helper in helpers {
                let guess = expected(&helper);
                let others = size - guess;
                let mut own = guess;
                let result = media
                    .helpers
                    .get(helper, |received, exact| {
                        own = exact.unwrap_or(guess);
                        media.fetch.send_replace(Fetch::Running {
                            received: before + received,
                            size: others + own,
                        });
                    })
                    .await;
                if let Err(message) = result {
                    end = Fetch::Failed(message);
                    break;
                }
                media.updates.send_if_modified(|updates| match updates {
                    Updates::Known(newer) => {
                        newer.retain(|one| *one != helper);
                        true
                    }
                    _ => false,
                });
                before += own;
                size = others + own;
            }
            // There may be more to choose from now.
            media.listings.lock().unwrap().clear();
            media.ready.lock().unwrap().take();
            media.fetch.send_replace(end);
        });
        self.fetch.subscribe()
    }

    /// How far [`Self::fetch`] is.
    pub fn fetching(&self) -> watch::Receiver<Fetch> {
        self.fetch.subscribe()
    }

    /// Looks for newer versions of the programs that Oxihaul downloaded. Does
    /// nothing while that is already happening.
    pub fn check(self: &Arc<Self>) -> watch::Receiver<Updates> {
        let started = self.updates.send_if_modified(|updates| {
            let idle = *updates != Updates::Checking;
            *updates = Updates::Checking;
            idle
        });
        if started {
            let media = self.clone();
            tokio::spawn(async move {
                let mut newer = Vec::new();
                for helper in Helper::ALL {
                    match media.helpers.has_newer(helper).await {
                        Ok(true) => newer.push(helper),
                        Ok(false) => {}
                        Err(message) => {
                            media.updates.send_replace(Updates::Failed(message));
                            return;
                        }
                    }
                }
                media.updates.send_replace(Updates::Known(newer));
            });
        }
        self.updates.subscribe()
    }

    /// What [`Self::check`] found.
    pub fn updates(&self) -> watch::Receiver<Updates> {
        self.updates.subscribe()
    }

    /// Finds out what can be downloaded from a page.
    pub async fn list(&self, page: &Page) -> Result<Arc<Listing>, Error> {
        let listing = {
            let mut listings = self.listings.lock().unwrap();
            listings.retain(|_, known| known.at.elapsed() < REMEMBERED);
            // Asking twice at the same time waits for the same answer.
            listings
                .entry(page.clone())
                .or_insert_with(|| Remembered {
                    at: Instant::now(),
                    listing: Arc::default(),
                })
                .listing
                .clone()
        };
        listing
            .get_or_try_init(|| async { self.look(page).await.map(Arc::new) })
            .await
            .cloned()
    }

    async fn look(&self, page: &Page) -> Result<Listing, Error> {
        let program = self
            .helpers
            .find(Helper::YtDlp)
            .ok_or(Error::NoHelpers)?
            .program;
        let _turn = self
            .looks
            .acquire()
            .await
            .map_err(|_| Error::Temporary("Oxihaul is closing.".into()))?;
        let from_page = self.look_at_page(&program, page);
        if page.streams.is_empty() {
            return from_page.await;
        }
        // The page may take a while, only to say nothing. So both begin now.
        let (mut from_page, mut from_streams) =
            (pin!(from_page), pin!(self.look_at_streams(&program, page)));
        let (from_page, from_streams) = tokio::select! {
            biased;
            answer = &mut from_page => match answer {
                // The page knows more sizes, and the title.
                Ok(listing) => return Ok(listing),
                Err(Error::Protected) => return Err(Error::Protected),
                Err(error) => (Err(error), from_streams.await),
            },
            answer = &mut from_streams => (from_page.await, answer),
        };
        match (from_page, from_streams) {
            (Ok(listing), _) => Ok(listing),
            (Err(Error::Protected), _) => Err(Error::Protected),
            (_, Err(error @ (Error::Protected | Error::Live))) => Err(error),
            (from_page, from_streams) => from_streams.or(from_page),
        }
    }

    async fn look_at_page(&self, program: &Path, page: &Page) -> Result<Listing, Error> {
        let referer = page.referer.as_deref();
        let from_page = self.ask(program, &page.url, referer, &[]).await;
        let Some(link) = page.media_url.as_deref() else {
            return from_page;
        };
        match from_page {
            // The player shows it, so its own link may work.
            Err(Error::NothingFound | Error::Final(_)) => self
                .ask(program, link, Some(&page.url), &[])
                .await
                .or(from_page),
            answer => answer,
        }
    }

    /// Finds a video through what its player loaded.
    async fn look_at_streams(&self, program: &Path, page: &Page) -> Result<Listing, Error> {
        let title = page.title.as_deref().map(str::trim);
        let title = title.filter(|title| !title.is_empty()).unwrap_or("video");
        let (lists, others): (Vec<_>, Vec<_>) = page
            .streams
            .iter()
            .partition(|stream| stream.kind == StreamKind::Playlist);
        let mut problem = Error::NothingFound;
        for stream in lists.iter().take(MOST_PLAYLISTS) {
            let (referer, headers) = (stream.referer.as_deref(), stream.headers());
            let Some(link) = stream.links.first() else {
                continue;
            };
            match self.ask(program, link, referer, &headers).await {
                Ok(mut listing) => {
                    listing.title = title.into();
                    return Ok(listing);
                }
                Err(error @ (Error::Protected | Error::Live)) => return Err(error),
                Err(error) => problem = error,
            }
        }
        let Some(first) = others.first() else {
            return Err(problem);
        };
        let ffmpeg = self.helpers.find(Helper::Ffmpeg).map(|found| found.program);
        let ffprobe = ffmpeg.as_deref().and_then(|program| {
            let name = program.file_name()?.to_str()?.replace("ffmpeg", "ffprobe");
            Some(program.with_file_name(name)).filter(|program| program.is_file())
        });
        let tools = pieces::Tools {
            client: &pieces::client()?,
            ffprobe: ffprobe.as_deref(),
            folder: &self.folder()?,
        };
        let (answer, tracks) = timeout(LONGEST_LOOK, pieces::look(&others, title, &tools))
            .await
            .map_err(|_| Error::Temporary("The site takes too long to answer.".into()))??;
        let mut listing = formats::read(&answer, &page.url, ffmpeg.is_some())?;
        listing.referer = first.referer.clone();
        for choice in &mut listing.choices {
            let recipe = &mut choice.recipe;
            let needed = |track: &&Track| recipe.formats.split('+').any(|id| id == track.id);
            recipe.tracks = tracks.iter().filter(needed).cloned().collect();
            recipe.headers = first.headers();
        }
        Ok(listing)
    }

    async fn ask(
        &self,
        program: &Path,
        link: &str,
        referer: Option<&str>,
        headers: &[(String, String)],
    ) -> Result<Listing, Error> {
        let link = web_link(link)?;
        let look = async {
            let quick = self.run(program, &link, referer, headers, true).await;
            // A live video has nothing else, for example.
            let missed = match &quick {
                Ok((_, errors)) => errors.iter().any(|line| {
                    line.contains("formats have been skipped")
                        || line.contains("challenge solving failed")
                }),
                Err(error) => matches!(error, Error::NothingFound | Error::Final(_)),
            };
            if missed && is_youtube(&link) {
                return self.run(program, &link, referer, headers, false).await;
            }
            quick
        };
        let (answer, _) = timeout(LONGEST_LOOK, look)
            .await
            .map_err(|_| Error::Temporary("The site takes too long to answer.".into()))??;
        let answer = serde_json::from_str(&answer)
            .map_err(|_| Error::Final("yt-dlp's answer makes no sense.".into()))?;
        let ffmpeg = self.helpers.find(Helper::Ffmpeg).is_some();
        let mut listing = formats::read(&answer, link.as_str(), ffmpeg)?;
        listing.referer = referer.map(String::from);
        for choice in &mut listing.choices {
            choice.recipe.headers = headers.to_vec();
        }
        self.get_ready(program);
        Ok(listing)
    }

    /// Asks yt-dlp about a link. Returns its answer, and its warnings.
    async fn run(
        &self,
        program: &Path,
        link: &Url,
        referer: Option<&str>,
        headers: &[(String, String)],
        quick: bool,
    ) -> Result<(String, Vec<String>), Error> {
        let arguments = self.look_arguments(referer, headers, quick);
        let ready = self
            .ready
            .lock()
            .unwrap()
            .take_if(|ready| ready.arguments == arguments && ready.running.is_there());
        let mut running = match ready {
            Some(ready) => ready.running,
            None => Running::waiting(program, &self.folder()?, &arguments)?,
        };
        // It has ended already if this fails, and says why.
        let _ = running.tell(link.as_str());
        let (mut answer, mut errors) = (String::new(), Vec::new());
        while let Some(line) = running.next().await {
            match line {
                Line::Out(line) if line.starts_with('{') => answer = line,
                Line::Out(_) => {}
                Line::Err(line) => keep(&mut errors, line),
            }
        }
        if !running.ended().await?.success() || answer.is_empty() {
            return Err(error::from_output(&errors));
        }
        Ok((answer, errors))
    }

    /// Starts yt-dlp for the next page, because one often follows another. It
    /// doesn't go online before it has a link.
    fn get_ready(&self, program: &Path) {
        let arguments = self.look_arguments(None, &[], true);
        let started = self
            .folder()
            .and_then(|folder| Running::waiting(program, &folder, &arguments));
        let Ok(running) = started else {
            return;
        };
        let since = Instant::now();
        *self.ready.lock().unwrap() = Some(Ready {
            since,
            arguments,
            running,
        });
        let ready = Arc::downgrade(&self.ready);
        tokio::spawn(async move {
            sleep(READY).await;
            if let Some(ready) = ready.upgrade() {
                let mut ready = ready.lock().unwrap();
                // Another one may wait there by now.
                drop(ready.take_if(|ready| ready.since == since));
            }
        });
    }

    fn folder(&self) -> Result<PathBuf, Error> {
        let folder = self.helpers.folder();
        fs::create_dir_all(folder).map_err(|error| Error::Final(error.to_string()))?;
        Ok(folder.to_owned())
    }

    /// The link itself comes later, so the program can start before it's known.
    fn look_arguments(
        &self,
        referer: Option<&str>,
        headers: &[(String, String)],
        quick: bool,
    ) -> Vec<String> {
        let mut arguments = self.arguments(referer, headers);
        if quick {
            arguments.push(QUICK.into());
        }
        arguments.extend(["--dump-single-json", "--batch-file=-"].map(String::from));
        arguments
    }

    /// What every call needs. The user's own settings for yt-dlp don't count,
    /// because they could change names and folders.
    fn arguments(&self, referer: Option<&str>, headers: &[(String, String)]) -> Vec<String> {
        let mut arguments: Vec<String> = [
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-playlist",
            "--playlist-items=1",
            "--color=never",
            "--encoding=utf-8",
        ]
        .map(String::from)
        .into();
        let cache = self.helpers.folder().join("cache");
        arguments.push(format!("--cache-dir={}", cache.display()));
        if let Some(ffmpeg) = self.helpers.find(Helper::Ffmpeg)
            && let Some(folder) = ffmpeg.program.parent()
        {
            arguments.push(format!("--ffmpeg-location={}", folder.display()));
        }
        if let Some(deno) = self.helpers.find(Helper::Deno) {
            arguments.push(format!("--js-runtimes=deno:{}", deno.program.display()));
        }
        if let Some(referer) = referer.and_then(|referer| web_link(referer).ok()) {
            arguments.push(format!("--add-headers=Referer:{referer}"));
        }
        for (name, value) in headers {
            arguments.push(format!("--add-headers={name}:{value}"));
        }
        arguments
    }

    /// Downloads into a folder, and returns the finished file in it. Dropping
    /// the future stops everything. The same order then continues.
    pub async fn download(
        &self,
        order: Order<'_>,
        mut show: impl FnMut(Step),
    ) -> Result<PathBuf, Error> {
        let recipe = order.recipe;
        let program = self
            .helpers
            .find(Helper::YtDlp)
            .ok_or(Error::NoHelpers)?
            .program;
        if recipe.then != Then::Nothing && self.helpers.find(Helper::Ffmpeg).is_none() {
            return Err(Error::NoFfmpeg);
        }
        let link = web_link(order.link)?;
        let what = if recipe.tracks.is_empty() {
            vec!["--".into(), link.into()]
        } else {
            let (tracks, headers) = (&recipe.tracks, &recipe.headers);
            let info = pieces::info(tracks, link.as_str(), order.referer, headers);
            fs::write(order.folder.join(INFO), info.to_string()).map_err(|error| {
                match error.kind() {
                    io::ErrorKind::StorageFull => Error::DiskFull,
                    _ => Error::Final(error.to_string()),
                }
            })?;
            vec![format!("--load-info-json={INFO}")]
        };
        let arguments = [
            self.arguments(order.referer, &recipe.headers),
            order_arguments(&order),
            what,
        ]
        .concat();

        let mut running = Running::start(&program, order.folder, &arguments)?;
        let mut tally = Tally::new(recipe);
        let mut errors = Vec::new();
        while let Some(line) = running.next().await {
            let line = match line {
                Line::Out(line) => line,
                Line::Err(line) => {
                    keep(&mut errors, line);
                    continue;
                }
            };
            if let Some(step) = line
                .strip_prefix(MARK)
                .and_then(|text| serde_json::from_str(text).ok())
                .and_then(|report| tally.add(report))
            {
                show(step);
            }
        }
        if !running.ended().await?.success() {
            return Err(error::from_output(&errors));
        }
        Self::finished(order.folder, &recipe.extension)
            .ok_or_else(|| Error::Final("yt-dlp finished without a file.".into()))
    }

    /// Finds the finished file. Unfinished ones have two dots in their names.
    pub fn finished(folder: &Path, extension: &str) -> Option<PathBuf> {
        let expected = folder.join(format!("{NAME}.{extension}"));
        if expected.is_file() {
            return Some(expected);
        }
        let mut found = fs::read_dir(folder)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_stem() == Some(OsStr::new(NAME))
                    && path
                        .extension()
                        .is_some_and(|kind| kind != "part" && kind != "ytdl")
                    && path.is_file()
            });
        let only = found.next()?;
        found.next().is_none().then_some(only)
    }
}

fn order_arguments(order: &Order) -> Vec<String> {
    let recipe = order.recipe;
    let mut arguments = vec![
        format!("--format={}", recipe.formats),
        format!("--output={NAME}.%(ext)s"),
        "--no-mtime".into(),
        // Otherwise the parts that didn't come would be missing from the video.
        "--abort-on-unavailable-fragments".into(),
        "--quiet".into(),
        "--progress".into(),
        "--newline".into(),
        "--progress-delta=0.25".into(),
        format!(
            "--progress-template=download:{MARK}%(progress.{{status,filename,downloaded_bytes,total_bytes,total_bytes_estimate}})j"
        ),
        format!("--progress-template=postprocess:{MARK}%(progress.{{status,postprocessor}})j"),
        format!("--socket-timeout={}", order.patience.as_secs().max(1)),
        format!("--concurrent-fragments={}", order.connections.max(1)),
    ];
    if let Some(limit) = order.speed_limit.filter(|limit| *limit > 0) {
        arguments.push(format!("--limit-rate={limit}"));
    }
    let extension = &recipe.extension;
    match recipe.then {
        Then::Nothing => {}
        Then::Join => arguments.push(format!("--merge-output-format={extension}")),
        // Only the outside changes. The audio itself is copied.
        Then::Repack => arguments.push(format!("--remux-video={extension}")),
        Then::Extract => {
            arguments.extend(["--extract-audio", "--audio-format=best"].map(String::from));
        }
        Then::Mp3 => arguments.extend(
            [
                "--extract-audio",
                "--audio-format=mp3",
                // The best quality with a changing bitrate.
                "--audio-quality=0",
            ]
            .map(String::from),
        ),
    }
    arguments
}

/// Only links to the web go to yt-dlp.
fn web_link(link: &str) -> Result<Url, Error> {
    Url::parse(link)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or(Error::NothingFound)
}

fn is_youtube(link: &Url) -> bool {
    let host = link.host_str().unwrap_or_default();
    ["youtube.com", "youtu.be", "youtube-nocookie.com"]
        .iter()
        .filter_map(|site| host.strip_suffix(site))
        .any(|rest| rest.is_empty() || rest.ends_with('.'))
}

fn keep(lines: &mut Vec<String>, line: String) {
    if lines.len() == KEPT_LINES {
        lines.remove(0);
    }
    lines.push(line);
}

/// One line about progress.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Report {
    status: String,
    filename: Option<String>,
    downloaded_bytes: Option<f64>,
    total_bytes: Option<f64>,
    total_bytes_estimate: Option<f64>,
    postprocessor: Option<String>,
}

/// Adds up the files of one download, since yt-dlp counts each one from zero.
struct Tally {
    /// Whether more files follow the first one.
    several: bool,
    expected: Option<u64>,
    files: Vec<(String, u64, u64)>,
}

impl Tally {
    fn new(recipe: &Recipe) -> Self {
        Self {
            several: recipe.formats.contains('+'),
            expected: recipe.size,
            files: Vec::new(),
        }
    }

    fn add(&mut self, report: Report) -> Option<Step> {
        if let Some(step) = report.postprocessor {
            // Only a move within the folder.
            return (report.status == "started" && step != "MoveFiles").then_some(Step::Finishing);
        }
        let name = report.filename?;
        let received = report.downloaded_bytes.unwrap_or(0.0) as u64;
        let size = report
            .total_bytes
            .or(report.total_bytes_estimate)
            .map_or(received, |size| (size as u64).max(received));
        match self.files.iter_mut().find(|(known, ..)| *known == name) {
            Some(file) => (file.1, file.2) = (received, size),
            None => self.files.push((name, received, size)),
        }
        let sum = |part: fn(&(String, u64, u64)) -> u64| self.files.iter().map(part).sum::<u64>();
        let (bytes, known) = (sum(|file| file.1), sum(|file| file.2));
        let size = if self.several {
            // Only the expected size counts the files that follow.
            self.expected.map(|expected| expected.max(known))
        } else {
            Some(known)
        };
        Some(Step::Received { bytes, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_youtube() {
        let is = |link: &str| is_youtube(&Url::parse(link).unwrap());
        assert!(is("https://www.youtube.com/watch?v=a"));
        assert!(is("https://youtu.be/a") && is("https://www.youtube-nocookie.com/embed/a"));
        assert!(!is("https://notyoutube.com/") && !is("https://youtube.com.a.test/"));
    }
}
