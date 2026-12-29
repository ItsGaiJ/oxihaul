//! The download engine: segments, resume, limits and the database.
//!
//! It knows nothing about windows or browsers.

mod error;
mod http;
mod job;
mod limiter;
mod lock;
mod model;
mod moving;
mod names;
mod segments;
mod store;

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

pub use error::Error;
pub use model::{
    Appearance, Checksum, Cookies, Download, Id, NewDownload, Preview, Problem, Progress, Settings,
    State,
};

use http::{Answer, Question, Visitor};
use job::{Active, Control, Job};
use limiter::Limiter;
use lock::Lock;
use store::Store;

pub const DEFAULT_CONNECTIONS: u32 = 8;
pub const MAX_CONNECTIONS: u32 = 32;

/// How long to wait for a download to stop, or for its lock.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct Config {
    /// Holds the database and lock files.
    pub data_dir: PathBuf,
    /// Connections for each download, unless it or its site says otherwise.
    pub connections: u32,
    /// Bytes per second for all downloads together.
    pub speed_limit: Option<u64>,
    pub connect_timeout: Duration,
    /// Longest silence before a connection counts as lost.
    pub read_timeout: Duration,
    /// Wait after the first failure. It doubles with each further one.
    pub retry_delay: Duration,
    pub longest_retry_delay: Duration,
    /// Failures in a row, without any progress, before giving up.
    pub attempts: u32,
    /// How often progress is flushed to disk and recorded.
    pub save_every: Duration,
}

impl Config {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            connections: DEFAULT_CONNECTIONS,
            speed_limit: None,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            retry_delay: Duration::from_secs(1),
            longest_retry_delay: Duration::from_secs(60),
            attempts: 10,
            save_every: Duration::from_secs(1),
        }
    }
}

/// Runs downloads. Clones share everything.
#[derive(Clone)]
pub struct Engine(Arc<Inner>);

struct Inner {
    config: Config,
    locks: PathBuf,
    client: reqwest::Client,
    store: Store,
    limiter: Limiter,
    active: Mutex<HashMap<Id, Active>>,
}

/// A download running in this process. It keeps running if this is dropped.
pub struct Running {
    pub id: Id,
    progress: watch::Receiver<Progress>,
}

impl Running {
    /// Follows the progress, for example to show it.
    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.clone()
    }

    /// Waits until the download finishes, fails or is paused.
    pub async fn ended(mut self) -> Progress {
        // The sender disappears only after the last update.
        let _ = self.progress.wait_for(|progress| progress.ended).await;
        self.progress.borrow().clone()
    }
}

impl Engine {
    pub fn open(config: Config) -> Result<Self, Error> {
        let locks = config.data_dir.join("locks");
        fs::create_dir_all(&locks)?;
        Ok(Self(Arc::new(Inner {
            client: http::client(config.connect_timeout)?,
            store: Store::open(&config.data_dir.join("oxihaul.db"))?,
            limiter: Limiter::new(config.speed_limit),
            active: Mutex::default(),
            locks,
            config,
        })))
    }

    /// Asks the server for a file's name and size, without downloading it.
    pub async fn look(&self, url: &str) -> Result<Preview, Error> {
        let url = http::parse_link(url)?;
        // The same question a download asks first, so the answer is the same.
        let question = Question {
            url: url.clone(),
            visitor: &Visitor::default(),
            page_url: None,
            range: Some((0, None)),
            if_range: None,
        };
        let config = &self.0.config;
        let limit = config.connect_timeout + config.read_timeout;
        let answer = http::ask(&self.0.client, question, limit)
            .await
            .map_err(|refusal| Error::Refused(refusal.into_message()))?;
        let (response, size) = match answer {
            Answer::Part {
                response, total, ..
            } => (Some(response), total),
            Answer::Whole { response, size } => (Some(response), size),
            Answer::OutOfRange { total } => (None, total),
        };
        Ok(Preview {
            file_name: http::file_name(response.as_ref(), &url),
            size,
        })
    }

    pub async fn settings(&self) -> Result<Settings, Error> {
        self.0.store.settings().await
    }

    pub async fn save_settings(&self, settings: Settings) -> Result<(), Error> {
        self.0.store.save_settings(settings).await
    }

    /// Adds a download to the list without starting it.
    pub async fn add(&self, mut new: NewDownload) -> Result<Id, Error> {
        let url = http::parse_link(&new.url)?;
        // Better to refuse it now than when it starts.
        let cookies = new.cookies.as_ref().map(|cookies| cookies.0.as_str());
        Visitor::new(&url, new.user_agent.as_deref(), cookies)?;
        new.url = url.into();
        // A page link is only sent along, so a bad one isn't worth failing for.
        new.page_url = new
            .page_url
            .and_then(|page| http::parse_link(&page).ok())
            .map(|mut page| {
                // The same parts that browsers leave out.
                page.set_fragment(None);
                let _ = page.set_username("");
                let _ = page.set_password(None);
                page.into()
            });
        new.folder = std::path::absolute(&new.folder)?;
        new.file_name = new.file_name.map(|name| names::sanitize(&name));
        self.0.store.add(new).await
    }

    /// Starts or continues a download.
    pub async fn start(&self, id: Id) -> Result<Running, Error> {
        // Another process may hold the lock for a moment just to look.
        let lock = Lock::take(&self.0.locks, id, Duration::from_secs(3))
            .await?
            .ok_or(Error::AlreadyRunning(id))?;
        let download = match self.0.store.get(id).await {
            Ok(download) => download,
            Err(error) => {
                lock.delete();
                return Err(error);
            }
        };
        if download.state == State::Done {
            lock.delete();
            return Err(Error::AlreadyDone(id));
        }
        if self.0.store.pause_requested(id).await? {
            self.0.store.request_pause(id, false).await?;
        }
        let progress = Job::spawn(self.0.clone(), download, lock);
        Ok(Running { id, progress })
    }

    /// Every download, oldest first.
    pub async fn list(&self) -> Result<Vec<Download>, Error> {
        let mut downloads = self.0.store.list().await?;
        for download in &mut downloads {
            if download.state.is_active() && !Lock::is_taken(&self.0.locks, download.id) {
                download.state = State::Paused;
                download.problem = Some(Problem::Interrupted);
                download.message = Some("Oxihaul stopped before this finished.".into());
            }
        }
        Ok(downloads)
    }

    pub async fn get(&self, id: Id) -> Result<Download, Error> {
        self.0.store.get(id).await
    }

    /// Pauses a download, whichever process runs it. Returns once its progress
    /// is saved.
    pub async fn pause(&self, id: Id) -> Result<(), Error> {
        let (_lock, download) = self.take_over(id).await?;
        // Keep the reason if it stopped by itself.
        if download.state == State::Queued || download.state.is_active() {
            self.0.store.set_state(id, State::Paused, None).await?;
        }
        Ok(())
    }

    /// Removes a download from the list, along with its unfinished file. A
    /// finished file stays unless `delete_file` is set.
    pub async fn remove(&self, id: Id, delete_file: bool) -> Result<(), Error> {
        let (lock, download) = self.take_over(id).await?;
        let file = match download.state {
            State::Done if delete_file => download.path(),
            State::Done => None,
            _ => download.part_path(),
        };
        if let Some(file) = file {
            delete_if_there(&file)?;
        }
        self.0.store.delete(id).await?;
        lock.delete();
        Ok(())
    }

    /// Gives a download a new link. Its progress is kept, and used if the file
    /// behind the new link turns out to be the same.
    pub async fn replace_link(&self, id: Id, url: &str) -> Result<(), Error> {
        let url = http::parse_link(url)?;
        let (_lock, download) = self.take_over(id).await?;
        if download.state == State::Done {
            return Err(Error::AlreadyDone(id));
        }
        // Cookies belong to one site, and must not reach another one.
        let same_site =
            http::parse_link(&download.url).is_ok_and(|old| old.origin() == url.origin());
        self.0.store.set_url(id, url.into(), same_site).await?;
        self.0.store.set_state(id, State::Queued, None).await
    }

    /// Chooses where the finished file goes. A running download isn't disturbed:
    /// its file moves at the end. If that fails, the file stays where it is, and
    /// the download gets a warning.
    pub async fn set_folder(&self, id: Id, folder: &Path) -> Result<(), Error> {
        let folder = std::path::absolute(folder)?;
        self.0.store.set_move_to(id, folder).await?;
        self.finish_move(id).await
    }

    /// Moves the files that were finished when a crash or a shutdown came in
    /// between.
    pub async fn finish_moves(&self) -> Result<(), Error> {
        for download in self.0.store.list().await? {
            if download.move_to.is_some() {
                self.finish_move(download.id).await?;
            }
        }
        Ok(())
    }

    async fn finish_move(&self, id: Id) -> Result<(), Error> {
        let download = self.0.store.get(id).await?;
        if download.state != State::Done || download.move_to.is_none() {
            // Whoever finishes it moves it too.
            return Ok(());
        }
        // Without the lock, it is being moved right now.
        if let Some(lock) = Lock::take(&self.0.locks, id, PATIENCE).await? {
            moving::settle(&self.0.store, id).await?;
            lock.delete();
        }
        Ok(())
    }

    /// Throws away the progress, so the next start begins again.
    pub async fn restart(&self, id: Id) -> Result<(), Error> {
        let (_lock, download) = self.take_over(id).await?;
        if download.state == State::Done {
            return Err(Error::AlreadyDone(id));
        }
        if let Some(part) = download.part_path() {
            delete_if_there(&part)?;
        }
        self.0.store.reset(id).await
    }

    /// Limits all downloads in this process together, in bytes per second.
    pub fn set_speed_limit(&self, limit: Option<u64>) {
        self.0.limiter.set(limit);
    }

    /// Limits one download, now and when it is continued later.
    pub async fn set_download_speed_limit(&self, id: Id, limit: Option<u64>) -> Result<(), Error> {
        self.0.store.set_speed_limit(id, limit).await?;
        if let Some(active) = self.0.active.lock().unwrap().get(&id) {
            active.limiter.set(limit);
        }
        Ok(())
    }

    /// Sets the most connections for one site, such as `example.com`.
    pub async fn set_site_connections(&self, site: &str, most: Option<u32>) -> Result<(), Error> {
        let site = site.trim().to_lowercase();
        self.0.store.set_site_connections(site, most).await
    }

    /// Pauses everything in this process, for a clean exit.
    pub async fn pause_all(&self) -> Result<(), Error> {
        let ids: Vec<Id> = self.0.active.lock().unwrap().keys().copied().collect();
        // Ask all of them first, so they stop at the same time.
        for id in &ids {
            self.stop_here(*id);
        }
        for id in ids {
            self.pause(id).await?;
        }
        Ok(())
    }

    fn stop_here(&self, id: Id) -> bool {
        match self.0.active.lock().unwrap().get(&id) {
            Some(active) => {
                active.control.send_replace(Control::Pause(None));
                true
            }
            None => false,
        }
    }

    /// Stops a download wherever it runs, and keeps others from starting it.
    async fn take_over(&self, id: Id) -> Result<(Lock, Download), Error> {
        self.0.store.get(id).await?;
        let quick = Lock::try_take(&self.0.locks, id)?;
        let lock = match quick {
            Some(lock) => lock,
            None => {
                let elsewhere = !self.stop_here(id);
                if elsewhere {
                    self.0.store.request_pause(id, true).await?;
                }
                let lock = Lock::take(&self.0.locks, id, PATIENCE).await?;
                if elsewhere {
                    self.0.store.request_pause(id, false).await?;
                }
                lock.ok_or(Error::DidNotStop(id))?
            }
        };
        match self.0.store.get(id).await {
            Ok(download) => Ok((lock, download)),
            Err(error) => {
                lock.delete();
                Err(error)
            }
        }
    }
}

fn delete_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
