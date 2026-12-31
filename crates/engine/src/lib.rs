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

use oxihaul_media::Media;
use tokio::sync::watch;

pub use error::Error;
pub use model::{
    Appearance, Category, Checksum, Cookies, DEFAULT_AT_ONCE, Download, Id, NewDownload, Place,
    Preview, Problem, Progress, Settings, SiteRule, Sort, State, has_type, tidy_types,
};
pub use names::{from_response as file_name, sanitize as safe_name};

use http::{Answer, Question, Visitor};
use job::{Active, Control, Job};
use limiter::Limiter;
use lock::Lock;
use store::Store;

/// Many servers allow fewer. Then a download goes on with as many as it gets.
pub const DEFAULT_CONNECTIONS: u32 = 16;
pub const MAX_CONNECTIONS: u32 = 32;

/// How long to wait for a download to stop, or for its lock.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct Config {
    /// Holds the database and lock files.
    pub data_dir: PathBuf,
    /// Connections for each download, unless the settings, its site or itself
    /// say otherwise.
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
    media: Arc<Media>,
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
            media: Media::new(&config.data_dir),
            active: Mutex::default(),
            locks,
            config,
        })))
    }

    /// What finds and downloads videos.
    pub fn media(&self) -> &Arc<Media> {
        &self.0.media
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
        self.0.store.take_turn(id).await?;
        let progress = Job::spawn(self.0.clone(), download, lock);
        Ok(Running { id, progress })
    }

    /// Puts downloads in the queue, where [`Self::run_queue`] finds them. Leaves
    /// out those that already run or are finished.
    pub async fn queue(&self, ids: &[Id]) -> Result<(), Error> {
        self.put_in_queue(ids, false).await
    }

    /// Like [`Self::queue`], but before all others.
    pub async fn queue_first(&self, ids: &[Id]) -> Result<(), Error> {
        self.put_in_queue(ids, true).await
    }

    async fn put_in_queue(&self, ids: &[Id], first: bool) -> Result<(), Error> {
        // Held until they are in the queue, so none of them starts meanwhile.
        let mut locks = Vec::new();
        for &id in ids {
            if let Some(lock) = Lock::try_take(&self.0.locks, id)? {
                locks.push((id, lock));
            }
        }
        let free = locks.iter().map(|(id, _)| *id).collect();
        self.0.store.queue(free, first).await
    }

    /// Starts what waits in the queue, until `most` downloads run in this
    /// process.
    pub async fn run_queue(&self, most: u32) -> Result<Vec<Running>, Error> {
        let mut started = Vec::new();
        while self.0.active.lock().unwrap().len() < most as usize {
            let Some(id) = self.0.store.next_in_queue().await? else {
                break;
            };
            match self.start(id).await {
                Ok(running) => started.push(running),
                Err(error) => {
                    tracing::warn!(id, %error, "a download in the queue can't start");
                    self.0.store.leave_queue(id).await?;
                }
            }
        }
        Ok(started)
    }

    /// Every download, oldest first.
    pub async fn list(&self) -> Result<Vec<Download>, Error> {
        let mut downloads = self.0.store.list().await?;
        for download in &mut downloads {
            if download.waiting {
                download.state = State::Queued;
            } else if download.state.is_active() && !Lock::is_taken(&self.0.locks, download.id) {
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
        self.0.store.leave_queue(id).await?;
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
        match download.state {
            State::Done if delete_file => {
                if let Some(file) = download.path() {
                    delete_if_there(&file)?;
                }
            }
            State::Done => {}
            _ => delete_part(&download).await?,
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
    /// the download gets a warning. One without a file begins there.
    pub async fn set_folder(&self, id: Id, folder: &Path) -> Result<(), Error> {
        let folder = std::path::absolute(folder)?;
        self.0.store.get(id).await?;
        if let Some(_lock) = Lock::try_take(&self.0.locks, id)? {
            let download = self.0.store.get(id).await?;
            if download.state != State::Done && !download.has_begun() {
                return self.0.store.set_folder(id, folder).await;
            }
        }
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
        delete_part(&download).await?;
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

    /// Every rule for a site, by name.
    pub async fn site_rules(&self) -> Result<Vec<SiteRule>, Error> {
        self.0.store.site_rules().await
    }

    /// Adds a rule, or replaces the one for the same site. The site may be a
    /// whole link. Returns how it was understood.
    pub async fn save_site_rule(&self, mut rule: SiteRule) -> Result<SiteRule, Error> {
        rule.site = http::site(&rule.site).ok_or(Error::BadSite)?;
        rule.connections = rule.connections.map(|most| most.clamp(1, MAX_CONNECTIONS));
        self.0.store.save_site_rule(rule.clone()).await?;
        Ok(rule)
    }

    pub async fn remove_site_rule(&self, site: &str) -> Result<(), Error> {
        self.0.store.remove_site_rule(site.to_owned()).await
    }

    /// The rule that decides whether downloads from a page stay with the browser.
    /// If there is none yet, this is what a new one would be.
    pub async fn site_of(&self, url: &str) -> Result<SiteRule, Error> {
        let rule = self.0.rule_for(&http::parse_link(url)?).await?;
        let site = http::site(url).ok_or(Error::BadSite)?;
        Ok(match rule {
            Some(rule) if rule.never_catch || rule.site == site => rule,
            // It's for a larger part of the site, so its other limits still count.
            Some(rule) => SiteRule { site, ..rule },
            None => SiteRule {
                site,
                ..SiteRule::default()
            },
        })
    }

    /// Leaves downloads from the site of a page to the browser, or takes them
    /// again. Returns the site that the rule is for.
    pub async fn leave_site(&self, url: &str, never_catch: bool) -> Result<String, Error> {
        let rule = SiteRule {
            never_catch,
            ..self.site_of(url).await?
        };
        let others = self.0.store.site_rules().await?;
        let mut others = others.iter().filter(|other| other.site != rule.site);
        // It would say nothing any more, unless another one leaves the site too.
        if !never_catch
            && rule.connections.is_none()
            && !others.any(|other| other.covers(&rule.site))
        {
            self.remove_site_rule(&rule.site).await?;
            return Ok(rule.site);
        }
        Ok(self.save_site_rule(rule).await?.site)
    }

    /// Whether the user wants this file to stay with the browser.
    /// `content_disposition` is what the server said about it, and `shown` is the
    /// page it was found on.
    pub async fn is_left_to_browser(
        &self,
        url: &str,
        name: Option<&str>,
        content_disposition: Option<&str>,
        shown: Option<&str>,
    ) -> Result<bool, Error> {
        let url = http::parse_link(url)?;
        // Many sites keep their files on another one.
        let shown = shown.and_then(|page| http::parse_link(page).ok());
        for one in [Some(&url), shown.as_ref()].into_iter().flatten() {
            let rule = self.0.rule_for(one).await?;
            if rule.is_some_and(|rule| rule.never_catch) {
                return Ok(true);
            }
        }
        let types = self.0.store.settings().await?.left_types;
        let name = match name {
            Some(name) => names::sanitize(name),
            None => names::from_response(content_disposition.map(str::as_bytes), &url),
        };
        Ok(has_type(&name, &types))
    }

    /// Every category, in the order in which they are tried.
    pub async fn categories(&self) -> Result<Vec<Category>, Error> {
        self.0.store.categories().await
    }

    /// Adds a category or changes one. Downloads already in the list stay where
    /// they are.
    pub async fn save_category(&self, mut category: Category) -> Result<Id, Error> {
        category.name = category.name.trim().to_owned();
        if category.name.is_empty() {
            return Err(Error::NoName);
        }
        category.extensions = tidy_types(&category.extensions);
        self.0.store.save_category(category).await
    }

    /// Removes a category. Its downloads and files stay.
    pub async fn remove_category(&self, id: Id) -> Result<(), Error> {
        self.0.store.remove_category(id).await
    }

    /// Changes the category of a download. Its file stays where it is.
    pub async fn set_category(&self, id: Id, category: Option<Id>) -> Result<(), Error> {
        self.0.store.set_category(id, category).await
    }

    /// Stops everything in this process, for an exit that isn't the end: the
    /// downloads are first in the queue at the next start.
    pub async fn suspend(&self) -> Result<(), Error> {
        let ids = self.pause_running().await?;
        // Only those that this stopped, and not one that finished or failed.
        let mut stopped = Vec::new();
        for id in ids {
            let download = self.0.store.get(id).await?;
            if download.state == State::Paused && download.problem.is_none() {
                stopped.push(id);
            }
        }
        self.queue_first(&stopped).await
    }

    /// Pauses everything in this process and in the queue.
    pub async fn pause_all(&self) -> Result<(), Error> {
        self.0.store.pause_queue().await?;
        self.pause_running().await.map(drop)
    }

    async fn pause_running(&self) -> Result<Vec<Id>, Error> {
        let mut ids: Vec<Id> = self.0.active.lock().unwrap().keys().copied().collect();
        ids.sort_unstable();
        // Ask all of them first, so they stop at the same time.
        for id in &ids {
            self.stop_here(*id);
        }
        for id in &ids {
            self.pause(*id).await?;
        }
        Ok(ids)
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

impl Inner {
    /// The rule that fits a link best: one for `files.a.com` before `a.com`.
    async fn rule_for(&self, url: &reqwest::Url) -> Result<Option<SiteRule>, Error> {
        let host = url.host_str().unwrap_or_default();
        let rules = self.store.site_rules().await?;
        Ok(rules
            .into_iter()
            .filter(|rule| rule.covers(host))
            .max_by_key(|rule| rule.site.len()))
    }
}

/// Deletes what is unfinished. The names were recorded before anything was
/// created, so this is never someone else's file.
async fn delete_part(download: &Download) -> io::Result<()> {
    match download.part_path() {
        Some(folder) if download.media.is_some() => job::delete_folder(folder).await,
        Some(file) => delete_if_there(&file),
        None => Ok(()),
    }
}

fn delete_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
