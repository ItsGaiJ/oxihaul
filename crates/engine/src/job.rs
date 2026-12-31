//! Runs one download from start to finish.
//!
//! A job owns a few workers, one for each connection. The job decides what they
//! do, saves progress and handles failures; workers only move bytes.

mod media;

use std::fs::File;
use std::future::pending;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Response, Url};
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::watch;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout};

pub use media::delete_folder;

use crate::http::{self, Answer, Question, Refusal, Visitor};
use crate::limiter::Limiter;
use crate::lock::Lock;
use crate::model::ChecksumKind;
use crate::segments::{Saved, Segments};
use crate::store::Meta;
use crate::{
    Checksum, Download, Error, Id, Inner, MAX_CONNECTIONS, Problem, Progress, Sort, State, names,
};

/// Collect this much before writing, so the disk isn't asked too often.
const BUFFER: usize = 256 * 1024;
/// Write at least this often, so slow downloads don't lose much in a crash.
const WRITE_EVERY: Duration = Duration::from_millis(500);
/// By then, a server knows that a connection is closed.
const SERVER_NOTICES: Duration = Duration::from_secs(1);
/// How often progress is shown.
const SHOW_EVERY: Duration = Duration::from_millis(250);

/// A download running in this process, as others can reach it.
pub struct Active {
    pub control: watch::Sender<Control>,
    pub limiter: Arc<Limiter>,
    disk: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum Control {
    Run,
    /// Stop and keep the progress, with a reason if the user didn't ask for it.
    Pause(Option<(Problem, String)>),
}

/// Why a job ended before the download was done.
enum Ended {
    Stopped(State, Option<(Problem, String)>),
    Broken(Error),
}

impl Ended {
    fn failed(problem: Problem, message: impl Into<String>) -> Self {
        Self::Stopped(State::Failed, Some((problem, message.into())))
    }

    fn expired(message: &str) -> Self {
        let message = format!("Link expired or refused. {message}");
        Self::Stopped(State::LinkExpired, Some((Problem::Server, message)))
    }

    fn file(error: &io::Error) -> Self {
        if is_full(error) {
            return Self::Stopped(State::Paused, Some(disk_full()));
        }
        Self::failed(Problem::File, format!("The file can't be written: {error}"))
    }
}

impl From<Error> for Ended {
    fn from(error: Error) -> Self {
        Self::Broken(error)
    }
}

fn is_full(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    )
}

fn disk_full() -> (Problem, String) {
    (Problem::DiskFull, "The disk is full.".into())
}

/// Counts failures in a row. Any progress starts the count again.
struct Patience {
    failures: u32,
    written: u64,
}

impl Patience {
    /// How long to wait before the next try, or `None` to give up.
    fn next(&mut self, config: &crate::Config, written: Option<u64>) -> Option<Duration> {
        if let Some(written) = written
            && written > self.written
        {
            self.written = written;
            self.failures = 0;
        }
        self.failures += 1;
        if self.failures > config.attempts {
            return None;
        }
        let delay = config
            .retry_delay
            .saturating_mul(1 << (self.failures - 1).min(20))
            .min(config.longest_retry_delay);
        // Up to a quarter more, so many downloads don't all return at once.
        Some(delay.mul_f64(1.0 + fastrand::f64() / 4.0))
    }
}

pub struct Job {
    inner: Arc<Inner>,
    download: Download,
    visitor: Visitor,
    limiter: Arc<Limiter>,
    progress: watch::Sender<Progress>,
}

/// The first answer, already open.
type First = (Response, Option<u64>);

impl Job {
    pub fn spawn(inner: Arc<Inner>, download: Download, lock: Lock) -> watch::Receiver<Progress> {
        let id = download.id;
        let limiter = Arc::new(Limiter::new(download.speed_limit));
        let (control, commands) = watch::channel(Control::Run);
        inner.active.lock().unwrap().insert(
            id,
            Active {
                control,
                limiter: limiter.clone(),
                disk: None,
            },
        );
        let (progress, shown) = watch::channel(Progress {
            state: State::Connecting,
            received: download.written,
            size: download.size,
            file_name: download.file_name.clone(),
            problem: None,
            message: None,
            warning: download.warning.clone(),
            ended: false,
        });
        let job = Self {
            inner,
            download,
            visitor: Visitor::default(),
            limiter,
            progress,
        };
        tokio::spawn(job.run(commands, lock));
        shown
    }

    async fn run(mut self, commands: watch::Receiver<Control>, lock: Lock) {
        let id = self.download.id;
        let inner = self.inner.clone();
        let mut stopping = pin!(wait_for_stop(inner.clone(), id, commands));
        let result = self.download(stopping.as_mut()).await;
        let (state, problem) = match result {
            Ok(()) => (State::Done, None),
            Err(Ended::Stopped(state, problem)) => (state, problem),
            Err(Ended::Broken(error)) => (State::Failed, Some((Problem::File, error.to_string()))),
        };
        tracing::info!(id, state = state.as_str(), ?problem, "download ended");
        if let Err(error) = inner.store.set_state(id, state, problem.clone()).await {
            tracing::error!(id, %error, "the final state can't be saved");
        }
        let moved = match state {
            State::Done => crate::moving::settle(&inner.store, id).await,
            _ => Ok(self.download),
        };
        inner.active.lock().unwrap().remove(&id);
        // Let go of the lock before saying so, since the next step may need it.
        if state == State::Done {
            lock.delete();
        } else {
            drop(lock);
        }
        let (problem, message) = problem.unzip();
        self.progress.send_modify(|progress| {
            progress.state = state;
            progress.problem = problem;
            progress.message = message;
            match moved {
                Ok(download) => {
                    progress.file_name = download.file_name;
                    progress.warning = download.warning;
                }
                Err(error) => tracing::error!(id, %error, "a finished file wasn't moved"),
            }
            progress.ended = true;
        });
    }

    async fn download(
        &mut self,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<(), Ended> {
        if self.was_already_renamed() {
            return Ok(());
        }
        if let Some(recipe) = self.download.media.clone() {
            return self.make(recipe, stopping).await;
        }
        self.visitor = self.inner.store.visitor(self.download.id).await?;
        let (file, segments, first) = if self.download.written > 0 {
            let (file, segments) = self.reopen().await?;
            (file, segments, None)
        } else {
            self.forget_empty_part().await?;
            let (response, file, segments) = self.connect(stopping.as_mut()).await?;
            (file, segments, response)
        };
        let file = Arc::new(file);
        if let Ok(disk) = oxihaul_platform::disk_id(&file)
            && let Some(active) = self.inner.active.lock().unwrap().get_mut(&self.download.id)
        {
            active.disk = Some(disk);
        }
        if !segments.complete() {
            self.transfer(file.clone(), segments, first, stopping.as_mut())
                .await?;
        }
        self.finish(file, stopping).await
    }

    /// Whether a crash came after the final rename but before it was recorded.
    fn was_already_renamed(&self) -> bool {
        let download = &self.download;
        let (Some(path), Some(part)) = (download.path(), download.part_path()) else {
            return false;
        };
        download.state == State::Finishing
            && !part.exists()
            && path
                .metadata()
                .is_ok_and(|file| file.is_file() && Some(file.len()) == download.size)
    }

    /// Continues a partial file.
    async fn reopen(&mut self) -> Result<(File, Segments), Ended> {
        let damaged = |message: &str| Err(Ended::failed(Problem::Damaged, message));
        let saved = self.inner.store.segments(self.download.id).await?;
        let Some(segments) = Segments::load(&saved) else {
            return damaged(
                "The saved progress is damaged. Start over to download the file again.",
            );
        };
        let part = self.download.part_path().unwrap_or_default();
        let file = match File::options().read(true).write(true).open(&part) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return damaged("The unfinished file is gone. Start over to download it again.");
            }
            Err(error) => return Err(Ended::file(&error)),
        };
        let length = file.metadata().map_err(|error| Ended::file(&error))?.len();
        if length < self.download.size.unwrap_or(self.download.written) {
            return damaged("The unfinished file is damaged. Start over to download it again.");
        }
        if !segments.complete() {
            if !self.download.resumable {
                return Err(Ended::failed(
                    Problem::Changed,
                    "This server can't continue a partial download. Start over to download the whole file.",
                ));
            }
            if self.meta().validator().is_none() {
                let warning = "The server gives no way to check that the file is still the same. Only its size was compared.";
                self.inner
                    .store
                    .set_warning(self.download.id, warning.into())
                    .await?;
                self.progress
                    .send_modify(|progress| progress.warning = Some(warning.into()));
            }
        }
        Ok((file, segments))
    }

    /// Nothing was saved, so begin again as if the download were new.
    async fn forget_empty_part(&mut self) -> Result<(), Ended> {
        if let Some(part) = self.download.part_path() {
            crate::delete_if_there(&part).map_err(|error| Ended::file(&error))?;
            self.inner.store.reset(self.download.id).await?;
        }
        Ok(())
    }

    /// Sends the first request, which is also the first segment, and creates
    /// the file.
    async fn connect(
        &mut self,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<(Option<First>, File, Segments), Ended> {
        self.set_state(State::Connecting).await?;
        let config = self.inner.config.clone();
        let url = http::parse_link(&self.download.url)?;
        let mut patience = Patience {
            failures: 0,
            written: 0,
        };
        let answer = loop {
            let question = Question {
                url: url.clone(),
                visitor: &self.visitor,
                page_url: self.download.page_url.as_deref(),
                range: Some((0, None)),
                if_range: None,
            };
            let limit = config.connect_timeout + config.read_timeout;
            let refusal = tokio::select! {
                ended = stopping.as_mut() => return Err(ended),
                answer = http::ask(&self.inner.client, question, limit) => match answer {
                    Ok(answer) => break answer,
                    Err(refusal) => refusal,
                },
            };
            let (message, wait) = match refusal {
                Refusal::Temporary(message) => (message, None),
                Refusal::Busy { message, wait } => (message, wait),
                Refusal::Expired(message) => return Err(Ended::expired(&message)),
                Refusal::Final(message) => return Err(Ended::failed(Problem::Server, message)),
            };
            let Some(delay) = patience.next(&config, None) else {
                return Err(Ended::failed(Problem::Network, message));
            };
            self.set_state(State::WaitingToRetry).await?;
            self.show_reason(&message);
            tokio::select! {
                ended = stopping.as_mut() => return Err(ended),
                () = sleep(wait.unwrap_or_default().max(delay)) => {}
            }
            self.set_state(State::Connecting).await?;
        };

        let (response, size, resumable, reach) = match answer {
            Answer::Part { start, .. } if start != 0 => {
                return Err(Ended::failed(
                    Problem::Server,
                    "The server sent the wrong part of the file.",
                ));
            }
            Answer::Part {
                response,
                end,
                total,
                ..
            } => (Some(response), total, total.is_some(), Some(end)),
            Answer::Whole { response, size } => (Some(response), size, false, size),
            // An empty file has no bytes to ask for.
            Answer::OutOfRange { total: Some(0) } => (None, Some(0), false, None),
            Answer::OutOfRange { .. } => {
                return Err(Ended::failed(
                    Problem::Server,
                    "The server refused to send the file from its beginning.",
                ));
            }
        };

        let none = HeaderMap::new();
        let headers = response.as_ref().map_or(&none, Response::headers);
        let meta = Meta {
            size,
            etag: http::etag(headers),
            last_modified: http::last_modified(headers),
            resumable,
        };
        let name = match &self.download.wanted_name {
            Some(name) => name.clone(),
            None => http::file_name(response.as_ref(), &url),
        };
        self.sort(&name).await?;
        let segments = Segments::new(size);
        let file = self.create(name, meta, &segments).await?;
        Ok((response.map(|response| (response, reach)), file, segments))
    }

    /// Chooses the category of a new file, and its folder, if nobody did.
    async fn sort(&mut self, name: &str) -> Result<(), Ended> {
        let sort = self.download.sort;
        if sort == Sort::Off {
            return Ok(());
        }
        let store = &self.inner.store;
        let categories = store.categories().await?;
        let found = match self.download.category {
            Some(id) => categories.into_iter().find(|category| category.id == id),
            None => categories.into_iter().find(|category| category.fits(name)),
        };
        let (category, folder) = found.map_or((None, None), |found| (Some(found.id), found.folder));
        let folder = folder
            .filter(|_| sort == Sort::Folder)
            .unwrap_or_else(|| self.download.folder.clone());
        store
            .sorted(self.download.id, category, folder.clone())
            .await?;
        self.download.category = category;
        self.download.folder = folder;
        self.download.sort = Sort::Off;
        Ok(())
    }

    async fn create(
        &mut self,
        name: String,
        meta: Meta,
        segments: &Segments,
    ) -> Result<File, Ended> {
        let size = meta.size;
        let (file, part) = self
            .begin(name, meta, segments.save(), |part| {
                let mut options = File::options();
                options.read(true).write(true).create_new(true).open(part)
            })
            .await?;
        if let Some(size) = size
            && let Err(error) = oxihaul_platform::reserve(&file, &part, size)
        {
            drop(file);
            let _ = crate::delete_if_there(&part);
            // Keep what the server said, to ask for a folder with more room.
            self.inner.store.forget_part(self.download.id).await?;
            self.download.part_name = None;
            return Err(Ended::file(&error));
        }
        Ok(file)
    }

    /// Picks a free name, records it and only then creates the file with `make`.
    /// A crash in between can't leave a file that nobody knows about.
    async fn begin<T>(
        &mut self,
        name: String,
        meta: Meta,
        segments: Vec<Saved>,
        make: impl Fn(&Path) -> io::Result<T>,
    ) -> Result<(T, PathBuf), Ended> {
        let store = &self.inner.store;
        let folder = self.download.folder.clone();
        std::fs::create_dir_all(&folder).map_err(|error| Ended::file(&error))?;
        let mut taken = names::taken_in(&folder).map_err(|error| Ended::file(&error))?;
        let (file, part) = loop {
            let file_name = names::unique(&name, &taken);
            let part_name = format!("{file_name}.part");
            taken.insert(names::fold(&file_name));
            let free = store
                .begin(
                    self.download.id,
                    folder.clone(),
                    file_name.clone(),
                    meta.clone(),
                    segments.clone(),
                )
                .await?;
            if !free {
                continue;
            }
            let part = folder.join(&part_name);
            match make(&part) {
                Ok(file) => {
                    self.download.file_name = Some(file_name);
                    self.download.part_name = Some(part_name);
                    break (file, part);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    // Forget the name, so nothing is ever deleted by mistake.
                    store.reset(self.download.id).await?;
                    return Err(Ended::file(&error));
                }
            }
        };
        self.download.size = meta.size;
        self.download.etag = meta.etag;
        self.download.last_modified = meta.last_modified;
        self.download.resumable = meta.resumable;
        self.progress.send_modify(|progress| {
            progress.size = meta.size;
            progress.file_name = self.download.file_name.clone();
        });
        Ok((file, part))
    }

    fn meta(&self) -> Meta {
        Meta {
            size: self.download.size,
            etag: self.download.etag.clone(),
            last_modified: self.download.last_modified.clone(),
            resumable: self.download.resumable,
        }
    }

    /// `usual` counts if neither the user nor a rule for the site says otherwise.
    async fn most_connections(&self, url: &Url, usual: u32) -> Result<usize, Ended> {
        if !self.download.resumable {
            return Ok(1);
        }
        let rule = self.inner.rule_for(url).await?;
        let for_site = rule.and_then(|rule| rule.connections);
        let wanted = match self.download.connections {
            Some(wanted) => wanted,
            None => {
                let settings = self.inner.store.settings().await?;
                settings.connections.unwrap_or(usual)
            }
        };
        let most = wanted.min(for_site.unwrap_or(MAX_CONNECTIONS));
        Ok(most.clamp(1, MAX_CONNECTIONS) as usize)
    }

    async fn transfer(
        &mut self,
        file: Arc<File>,
        segments: Segments,
        first: Option<First>,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<(), Ended> {
        let original = http::parse_link(&self.download.url)?;
        // Redirects often lead to a link that works for a while. Use it again
        // instead of following the redirect for every segment.
        let url = first
            .as_ref()
            .map_or(original.clone(), |(response, _)| response.url().clone());
        let usual = self.inner.config.connections;
        let wanted = self.most_connections(&original, usual).await?;
        // Goes down to what the server allows.
        let mut most = wanted;
        let (stop, stopped) = watch::channel(false);
        let resumable = self.download.resumable;
        let shared = Arc::new(Shared {
            inner: self.inner.clone(),
            meta: self.meta(),
            visitor: self.visitor.clone(),
            page_url: self.download.page_url.clone(),
            url: Mutex::new(url),
            segments: Mutex::new(segments),
            file,
            limiter: self.limiter.clone(),
            stopped,
            flush_failed: AtomicBool::new(false),
            #[cfg(test)]
            fail_after: tests::FAIL_AFTER.with(std::cell::Cell::get),
        });
        let mut last_saved = shared.lock().save();
        let mut workers: JoinSet<(usize, Exit)> = JoinSet::new();
        let mut patience = Patience {
            failures: 0,
            written: shared.lock().written(),
        };
        if let Some(first) = first {
            let index = shared.lock().assign(false);
            if let Some(index) = index {
                workers.spawn(shared.clone().work(index, Some(first)));
            }
        }

        let config = self.inner.config.clone();
        let mut show = interval(SHOW_EVERY);
        show.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut next_save = Instant::now() + config.save_every;
        let mut not_before = Instant::now();
        // When a connection last closed as it should.
        let mut closed: Option<Instant> = None;
        let ended = loop {
            if workers.is_empty() && shared.lock().complete() {
                break Ok(());
            }
            if Instant::now() >= not_before {
                while workers.len() < most {
                    let Some(index) = shared.lock().assign(resumable) else {
                        break;
                    };
                    workers.spawn(shared.clone().work(index, None));
                }
            }
            let state = if shared.lock().streaming() {
                State::Downloading
            } else if workers.is_empty() {
                State::WaitingToRetry
            } else {
                State::Connecting
            };
            self.set_state(state).await?;

            let exit = tokio::select! {
                ended = stopping.as_mut() => break Err(ended),
                Some(result) = workers.join_next() => match result {
                    Ok((_, exit)) => exit,
                    Err(error) => {
                        tracing::error!(%error, "a connection crashed");
                        break Err(Ended::failed(Problem::File, "An internal error stopped the download."));
                    }
                },
                _ = show.tick() => {
                    self.show(&shared);
                    if Instant::now() >= next_save {
                        if let Err(error) = self.save(&shared, &mut last_saved).await {
                            break Err(error);
                        }
                        next_save = Instant::now() + config.save_every;
                    }
                    continue;
                }
                () = sleep_until(not_before), if not_before > Instant::now() => continue,
            };

            let (message, wait) = match exit {
                Exit::Finished => {
                    closed = Some(Instant::now());
                    continue;
                }
                Exit::Refused(_) | Exit::Busy { .. } if !workers.is_empty() => {
                    // Others may get through, so this one was too many. The
                    // download only fails with the last one.
                    let wait = match exit {
                        Exit::Busy { wait, .. } => wait,
                        _ => None,
                    };
                    if closed.is_some_and(|closed| closed.elapsed() < SERVER_NOTICES) {
                        // The server may still count the one that just closed.
                        not_before = not_before.max(Instant::now() + SERVER_NOTICES);
                    } else {
                        most = workers.len();
                    }
                    if let Some(wait) = wait {
                        not_before = not_before.max(Instant::now() + wait);
                    }
                    continue;
                }
                Exit::Retry(message) | Exit::Refused(message) => {
                    if workers.is_empty() {
                        // None gets through. That is more likely the network than
                        // the server's limit.
                        most = wanted;
                    }
                    if resumable && Instant::now() < not_before {
                        // When the network fails, all connections break at once.
                        // That is one failure, and the wait for it has begun.
                        continue;
                    }
                    (message, None)
                }
                Exit::Busy { message, wait } => {
                    most = 1;
                    (message, wait)
                }
                Exit::Expired(message) => {
                    if !workers.is_empty() {
                        // It allows only this many at once, or the link worked
                        // only once. The open connections carry on.
                        most = workers.len();
                        continue;
                    }
                    let mut url = shared.url.lock().unwrap();
                    if *url == original {
                        break Err(Ended::expired(&message));
                    }
                    // Only the redirect's target expired. Ask for a new one.
                    *url = original.clone();
                    (message, None)
                }
                Exit::Changed(message) => {
                    let message = format!("{message} Start over to download it again.");
                    break Err(Ended::failed(Problem::Changed, message));
                }
                Exit::Final(message) => break Err(Ended::failed(Problem::Server, message)),
                Exit::Disk(error) => {
                    if is_full(&error) {
                        self.pause_same_disk();
                    }
                    break Err(Ended::file(&error));
                }
                Exit::Stopped => continue,
            };
            if workers.is_empty() {
                self.show_reason(&message);
            }
            let written = shared.lock().written();
            if !resumable {
                // The server can only start from the beginning. Record that
                // before anything is overwritten.
                *shared.lock() = Segments::new(self.download.size);
                if let Err(error) = self.save(&shared, &mut last_saved).await {
                    break Err(error);
                }
            }
            let Some(delay) = patience.next(&config, resumable.then_some(written)) else {
                break Err(Ended::failed(Problem::Network, message));
            };
            tracing::debug!(id = self.download.id, message, "trying again");
            not_before = Instant::now() + wait.unwrap_or_default().max(delay);
        };

        // Workers write what they already have before they stop.
        stop.send_replace(true);
        while workers.join_next().await.is_some() {}
        // After a failed flush, nothing written since the last save can be trusted.
        if !shared.flush_failed.load(Ordering::Relaxed) {
            self.save(&shared, &mut last_saved).await?;
        }
        self.show(&shared);
        if ended.is_ok() && self.download.size.is_none() {
            let size = shared.lock().written();
            self.inner.store.set_size(self.download.id, size).await?;
            self.download.size = Some(size);
            self.progress
                .send_modify(|progress| progress.size = Some(size));
        }
        ended
    }

    /// Flushes the file, then records the progress. The order matters: the
    /// record must never claim more than the disk holds.
    async fn save(&self, shared: &Shared, last: &mut Vec<Saved>) -> Result<(), Ended> {
        // Everything in this list was written before the flush begins.
        let segments = shared.lock().save();
        if segments == *last {
            return Ok(());
        }
        let file = shared.file.clone();
        if let Err(error) = blocking(move || file.sync_data()).await {
            shared.flush_failed.store(true, Ordering::Relaxed);
            if is_full(&error) {
                self.pause_same_disk();
            }
            return Err(Ended::file(&error));
        }
        self.inner
            .store
            .save_progress(self.download.id, segments.clone())
            .await?;
        *last = segments;
        Ok(())
    }

    /// Checks the file and gives it its final name.
    async fn finish(
        &mut self,
        file: Arc<File>,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<(), Ended> {
        self.set_state(State::Finishing).await?;
        let on_disk = |error: io::Error| Ended::file(&error);
        let size = self.download.size.unwrap_or_default();
        let check = self.download.checksum.clone();
        if let Some(wanted) = &check {
            let (cancel, cancelled) = watch::channel(false);
            let hashed = file.clone();
            let kind = wanted.kind;
            let work = blocking(move || hash(&hashed, kind, size, &cancelled));
            let found = tokio::select! {
                ended = stopping.as_mut() => {
                    cancel.send_replace(true);
                    return Err(ended);
                }
                found = work => found.map_err(on_disk)?,
            };
            if found != *wanted {
                return Err(Ended::failed(
                    Problem::Checksum,
                    "The file doesn't match its checksum. Start over to download it again.",
                ));
            }
        }

        let part = self.download.part_path().unwrap_or_default();
        let marked = part.clone();
        blocking(move || {
            if file.metadata()?.len() != size {
                file.set_len(size)?;
            }
            oxihaul_platform::settle(&file)?;
            file.sync_all()?;
            // Marking before the rename means the finished file always has it.
            if let Err(error) = oxihaul_platform::mark_downloaded(&marked) {
                tracing::warn!(%error, "the file can't be marked as downloaded");
            }
            Ok(())
        })
        .await
        .map_err(on_disk)?;
        self.rename(&part).await
    }

    /// Gives the finished file its name in the folder.
    async fn rename(&mut self, finished: &Path) -> Result<(), Ended> {
        let folder = self.download.folder.clone();
        let mut name = self.download.file_name.clone().unwrap_or_default();
        let wanted = name.clone();
        loop {
            let (from, to) = (finished.to_path_buf(), folder.join(&name));
            // Check for names that differ only in capitals too.
            let mut taken = names::taken_in(&folder).map_err(|error| Ended::file(&error))?;
            taken.remove(&names::fold(
                self.download.part_name.as_deref().unwrap_or_default(),
            ));
            let result = if taken.contains(&names::fold(&name)) {
                Err(io::ErrorKind::AlreadyExists.into())
            } else {
                blocking(move || oxihaul_platform::move_new(&from, &to)).await
            };
            match result {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    taken.insert(names::fold(&name));
                    name = names::unique(&wanted, &taken);
                    // Record the name first, so a crash after the rename still
                    // finds the file.
                    self.inner
                        .store
                        .set_file_name(self.download.id, name.clone())
                        .await?;
                    self.download.file_name = Some(name.clone());
                    self.progress
                        .send_modify(|progress| progress.file_name = Some(name.clone()));
                }
                Err(error) => {
                    return Err(Ended::failed(
                        Problem::File,
                        format!("The finished file can't be renamed: {error}"),
                    ));
                }
            }
        }
    }

    fn pause_same_disk(&self) {
        let active = self.inner.active.lock().unwrap();
        let Some(disk) = active.get(&self.download.id).and_then(|this| this.disk) else {
            return;
        };
        for (&id, other) in active.iter() {
            if id != self.download.id && other.disk == Some(disk) {
                other
                    .control
                    .send_replace(Control::Pause(Some(disk_full())));
            }
        }
    }

    async fn set_state(&mut self, state: State) -> Result<(), Ended> {
        if self.download.state != state {
            self.inner
                .store
                .set_state(self.download.id, state, None)
                .await?;
            self.download.state = state;
            self.progress.send_modify(|progress| {
                progress.state = state;
                if matches!(state, State::Downloading | State::Finishing) {
                    progress.message = None;
                }
            });
        }
        Ok(())
    }

    /// Says why it has to be tried again, until something arrives.
    fn show_reason(&self, message: &str) {
        self.progress
            .send_modify(|progress| progress.message = Some(message.into()));
    }

    fn show(&self, shared: &Shared) {
        let received = shared.lock().written();
        self.progress.send_if_modified(|progress| {
            let changed = progress.received != received;
            progress.received = received;
            changed
        });
    }
}

/// Finishes when this process or another one wants the download to stop.
async fn wait_for_stop(inner: Arc<Inner>, id: Id, mut commands: watch::Receiver<Control>) -> Ended {
    loop {
        let command = commands.borrow_and_update().clone();
        if let Control::Pause(problem) = command {
            return Ended::Stopped(State::Paused, problem);
        }
        tokio::select! {
            changed = commands.changed() => if changed.is_err() {
                pending::<()>().await;
            },
            () = sleep(Duration::from_millis(500)) => {
                if inner.store.pause_requested(id).await.unwrap_or(false) {
                    return Ended::Stopped(State::Paused, None);
                }
            }
        }
    }
}

/// Runs disk work without holding up the network.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    spawn_blocking(work).await.map_err(io::Error::other)?
}

fn hash(
    mut file: &File,
    kind: ChecksumKind,
    size: u64,
    cancelled: &watch::Receiver<bool>,
) -> io::Result<Checksum> {
    fn read_all<D: Digest>(
        file: &mut impl Read,
        cancelled: &watch::Receiver<bool>,
    ) -> io::Result<String> {
        let mut hash = D::new();
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            if *cancelled.borrow() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match file.read(&mut buffer)? {
                0 => break,
                read => hash.update(&buffer[..read]),
            }
        }
        Ok(hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
    file.seek(SeekFrom::Start(0))?;
    let mut file = file.take(size);
    let hex = match kind {
        ChecksumKind::Sha256 => read_all::<Sha256>(&mut file, cancelled)?,
        ChecksumKind::Sha512 => read_all::<Sha512>(&mut file, cancelled)?,
    };
    Ok(Checksum { kind, hex })
}

impl Meta {
    /// What to send as `If-Range`, so a changed file is noticed.
    fn validator(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|etag| http::is_strong(etag))
            .or(self.last_modified.as_deref())
    }

    /// Whether an answer is about the same file. Some servers ignore `If-Range`.
    fn matches(&self, headers: &HeaderMap, size: Option<u64>) -> Result<(), Exit> {
        if let (Some(old), Some(new)) = (self.size, size)
            && old != new
        {
            return Err(Exit::Changed(format!(
                "The file on the server has a different size: {new} bytes instead of {old}."
            )));
        }
        let same = match (&self.etag, http::etag(headers)) {
            (Some(old), Some(new)) => *old == new,
            _ => match (&self.last_modified, http::last_modified(headers)) {
                (Some(old), Some(new)) => *old == new,
                _ => true,
            },
        };
        if same {
            Ok(())
        } else {
            Err(Exit::Changed("The file on the server has changed.".into()))
        }
    }
}

/// How a worker ended.
enum Exit {
    /// Nothing left to do for this connection.
    Finished,
    Stopped,
    Retry(String),
    /// The server didn't even answer, or not in a useful way.
    Refused(String),
    Busy {
        message: String,
        wait: Option<Duration>,
    },
    Expired(String),
    Changed(String),
    Final(String),
    Disk(io::Error),
}

/// What the workers of one download have in common.
struct Shared {
    inner: Arc<Inner>,
    meta: Meta,
    visitor: Visitor,
    page_url: Option<String>,
    url: Mutex<Url>,
    segments: Mutex<Segments>,
    file: Arc<File>,
    limiter: Arc<Limiter>,
    stopped: watch::Receiver<bool>,
    flush_failed: AtomicBool,
    /// Lets tests fill the disk at a chosen byte.
    #[cfg(test)]
    fail_after: Option<u64>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Segments> {
        self.segments.lock().unwrap()
    }

    async fn work(self: Arc<Self>, index: usize, first: Option<First>) -> (usize, Exit) {
        let exit = match self.receive(index, first).await {
            Ok(()) => Exit::Finished,
            Err(exit) => exit,
        };
        self.lock().release(index);
        (index, exit)
    }

    async fn receive(&self, index: usize, first: Option<First>) -> Result<(), Exit> {
        let mut stopped = self.stopped.clone();
        let (mut response, reach) = match first {
            Some(first) => first,
            None => tokio::select! {
                _ = stopped.wait_for(|stop| *stop) => return Err(Exit::Stopped),
                answer = self.open(index) => answer?,
            },
        };
        if !self.lock().begin(index, reach) {
            return Ok(());
        }

        let mut buffer = Vec::with_capacity(BUFFER);
        let mut last_write = Instant::now();
        let end = loop {
            let chunk = tokio::select! {
                _ = stopped.wait_for(|stop| *stop) => break Err(Exit::Stopped),
                chunk = timeout(self.inner.config.read_timeout, response.chunk()) => chunk,
            };
            let bytes = match chunk {
                Ok(Ok(Some(bytes))) => bytes,
                Ok(Ok(None)) => break Ok(()),
                Ok(Err(error)) => break Err(Exit::Retry(http::describe(&error.without_url()))),
                Err(_) => break Err(Exit::Retry("The server stopped sending data.".into())),
            };
            buffer.extend_from_slice(&bytes);
            let due = buffer.len() >= BUFFER
                || last_write.elapsed() >= WRITE_EVERY
                || self.lock().reaches_end(index, buffer.len() as u64);
            let mut more = true;
            if due {
                more = self.write(index, &mut buffer).await?;
                last_write = Instant::now();
            }
            // Count the last bytes too, or small files would ignore the limit.
            tokio::select! {
                _ = stopped.wait_for(|stop| *stop) => break Err(Exit::Stopped),
                () = async {
                    self.limiter.take(bytes.len()).await;
                    self.inner.limiter.take(bytes.len()).await;
                } => {}
            }
            if !more {
                return Ok(());
            }
        };

        // Keep what arrived before the connection ended.
        let more = self.write(index, &mut buffer).await?;
        end?;
        let mut segments = self.lock();
        if !more {
            Ok(())
        } else if !segments.size_is_known(index) {
            segments.end_here(index);
            Ok(())
        } else if segments.at_reach(index) {
            Ok(())
        } else {
            Err(Exit::Retry("The connection closed too early.".into()))
        }
    }

    /// Asks for the rest of a piece, and checks that the file is still the same.
    async fn open(&self, index: usize) -> Result<First, Exit> {
        let (start, end) = self.lock().range(index);
        let question = Question {
            url: self.url.lock().unwrap().clone(),
            visitor: &self.visitor,
            page_url: self.page_url.as_deref(),
            range: self.meta.resumable.then_some((start, end)),
            if_range: self.meta.validator(),
        };
        let config = &self.inner.config;
        let limit = config.connect_timeout + config.read_timeout;
        let answer = http::ask(&self.inner.client, question, limit)
            .await
            .map_err(|refusal| match refusal {
                Refusal::Temporary(message) => Exit::Refused(message),
                Refusal::Busy { message, wait } => Exit::Busy { message, wait },
                Refusal::Expired(message) => Exit::Expired(message),
                Refusal::Final(message) => Exit::Final(message),
            })?;
        match answer {
            Answer::Part {
                response,
                start: sent,
                end,
                total,
            } => {
                self.meta.matches(response.headers(), total)?;
                if sent != start {
                    return Err(Exit::Final(
                        "The server sent the wrong part of the file.".into(),
                    ));
                }
                Ok((response, Some(end)))
            }
            Answer::Whole { response, size } => {
                self.meta.matches(response.headers(), size)?;
                if self.meta.resumable {
                    return Err(Exit::Changed(
                        "The server can't continue this file any more.".into(),
                    ));
                }
                Ok((response, size))
            }
            Answer::OutOfRange { .. } => Err(Exit::Changed(
                "The file on the server is shorter now.".into(),
            )),
        }
    }

    /// Writes the buffer to the file. Returns whether this connection should go
    /// on.
    async fn write(&self, index: usize, buffer: &mut Vec<u8>) -> Result<bool, Exit> {
        if !buffer.is_empty() {
            let (offset, allowed) = self.lock().claim(index, buffer.len() as u64);
            buffer.truncate(allowed as usize);
            #[cfg(test)]
            if self
                .fail_after
                .is_some_and(|limit| offset + allowed > limit)
            {
                return Err(Exit::Disk(io::ErrorKind::StorageFull.into()));
            }
            let data = std::mem::take(buffer);
            let file = self.file.clone();
            *buffer = blocking(move || {
                oxihaul_platform::write_all_at(&file, &data, offset)?;
                Ok(data)
            })
            .await
            .map_err(Exit::Disk)?;
            buffer.clear();
            self.lock().commit(index);
        }
        Ok(self.lock().wants_more(index))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use oxihaul_test_server::{Behaviour, TestServer};

    use super::*;
    use crate::{Config, Engine, NewDownload};

    thread_local! {
        pub static FAIL_AFTER: Cell<Option<u64>> = const { Cell::new(None) };
    }

    #[tokio::test]
    async fn a_full_disk_pauses_every_download_on_it() {
        let server = TestServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(Config::new(dir.path().join("data"))).unwrap();
        let slow = Behaviour {
            speed: Some(100_000),
            ..Behaviour::new(5_000_000)
        };
        let folder = dir.path().join("files");
        let other = NewDownload::new(server.add("/slow", slow), &folder);
        let other = engine.add(other).await.unwrap();
        let other = engine.start(other).await.unwrap();
        let mut progress = other.progress();
        progress.wait_for(|now| now.received > 0).await.unwrap();

        // Tests run on one thread, so this reaches the next job.
        FAIL_AFTER.set(Some(1_000_000));
        let full = NewDownload::new(server.add("/full", Behaviour::new(3_000_000)), &folder);
        let id = engine.add(full).await.unwrap();
        let full = engine.start(id).await.unwrap().ended().await;
        FAIL_AFTER.set(None);
        for ended in [full, other.ended().await] {
            assert_eq!(ended.state, State::Paused);
            assert_eq!(ended.problem, Some(Problem::DiskFull));
        }

        // With room again, it continues.
        let done = engine.start(id).await.unwrap().ended().await;
        assert_eq!(done.state, State::Done, "{done:?}");
        let expected = Behaviour::new(3_000_000).read(0, 3_000_000);
        assert!(std::fs::read(folder.join("full")).unwrap() == expected);
    }

    #[test]
    fn waits_longer_after_each_failure() {
        let config = Config::new("unused");
        let mut patience = Patience {
            failures: 0,
            written: 0,
        };
        let mut waits = Vec::new();
        while let Some(wait) = patience.next(&config, Some(0)) {
            waits.push(wait.as_secs_f64());
        }
        assert_eq!(waits.len(), config.attempts as usize);
        assert!((1.0..1.3).contains(&waits[0]));
        assert!((4.0..5.1).contains(&waits[2]));
        assert!(waits[9] <= 75.0);
        // Progress brings back the patience.
        assert!(patience.next(&config, Some(1)).unwrap().as_secs_f64() < 1.3);
    }
}
