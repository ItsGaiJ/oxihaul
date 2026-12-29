//! Runs downloads for the interface. Lives on tokio's threads.
//!
//! While no window is open and nothing downloads, it only waits for commands,
//! so an idle app uses no processor time.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use jiff::ZonedDateTime;
use oxihaul_engine::{
    Download, Engine, Id, NewDownload, Problem, Progress, Running, Settings, State,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use tokio::time::{Instant, sleep};

use crate::ui::{self, Row};
use crate::view;

/// How often the window is updated while something downloads here.
const FAST: Duration = Duration::from_millis(250);
/// How often the database is read again, for changes by the command line.
const SLOW: Duration = Duration::from_secs(1);

/// What the user can do.
#[derive(Debug)]
pub enum Command {
    /// A window opened and needs updates.
    Opened,
    Closed,
    /// Asks a server what is behind a link.
    Look(String),
    /// Downloads a link into a folder.
    Add(String, PathBuf),
    Save(Settings),
    Resume(Id),
    Restart(Id),
    Pause(Id),
    /// Leaves a finished file where it is.
    Remove(Id),
    /// Removes a download and its finished file.
    DeleteFile(Id),
    OpenFile(Id),
    OpenFolder(Id),
    CopyLink(Id),
    PauseAll,
    ResumeAll,
    Limit(Option<u64>),
    Quit,
}

/// What happened in one of the backend's own tasks.
enum Event {
    Added(Id),
    Started(Running),
    Ended(Id, Progress),
    /// Something changed in the database.
    Changed,
    Failed(String),
}

struct Backend {
    engine: Engine,
    events: UnboundedSender<Event>,
    notifications: bool,
    window_open: bool,
    running: HashMap<Id, Followed>,
    downloads: Vec<Download>,
    /// When `downloads` was read. `None` if it must be read again.
    read_at: Option<Instant>,
    /// What the window shows now.
    shown: Option<(Vec<Row>, String)>,
}

/// A download that runs in this process.
struct Followed {
    progress: watch::Receiver<Progress>,
    received: u64,
    since: Instant,
    speed: f64,
}

pub async fn run(engine: Engine, mut commands: UnboundedReceiver<Command>, notifications: bool) {
    let (sender, mut events) = unbounded_channel();
    let mut backend = Backend {
        engine,
        events: sender,
        notifications,
        window_open: false,
        running: HashMap::new(),
        downloads: Vec::new(),
        read_at: None,
        shown: None,
    };
    // Go on with what a crash or a shutdown of the computer interrupted.
    backend
        .resume_where(|download| download.problem == Some(Problem::Interrupted))
        .await;
    loop {
        let wait = if backend.running.is_empty() {
            SLOW
        } else {
            FAST
        };
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Quit) | None => break,
                Some(command) => backend.obey(command).await,
            },
            Some(event) = events.recv() => backend.react(event),
            () = sleep(wait), if backend.window_open => {}
        }
        if backend.window_open {
            backend.show().await;
        }
    }
    if let Err(error) = backend.engine.pause_all().await {
        tracing::error!("not everything could be paused: {error}");
    }
    let _ = slint::quit_event_loop();
}

impl Backend {
    async fn obey(&mut self, command: Command) {
        let engine = self.engine.clone();
        match command {
            Command::Opened => {
                self.window_open = true;
                self.read_at = None;
                self.shown = None;
            }
            Command::Closed => {
                self.window_open = false;
                self.downloads = Vec::new();
                self.shown = None;
            }
            Command::Look(link) => {
                tokio::spawn(async move {
                    let answer = engine.look(&link).await;
                    let answer = answer.map_err(|error| sentence(&error));
                    ui::run(move |ui| ui.show_preview(&link, answer));
                });
            }
            // Not in its own task, so the last change always wins.
            Command::Save(settings) => {
                if let Err(error) = engine.save_settings(settings).await {
                    let message = sentence(&error);
                    ui::run(move |ui| ui.show_notice(&message));
                }
            }
            Command::Add(link, folder) => {
                let events = self.events.clone();
                self.spawn(async move {
                    let id = engine
                        .add(NewDownload::new(link.trim(), folder))
                        .await
                        .map_err(|error| sentence(&error))?;
                    let _ = events.send(Event::Added(id));
                    start(&engine, id).await
                });
            }
            Command::Resume(id) => self.start(id),
            Command::Restart(id) => self.spawn(async move {
                engine.restart(id).await.map_err(|error| sentence(&error))?;
                start(&engine, id).await
            }),
            Command::Pause(id) => self.spawn(async move {
                engine.pause(id).await.map_err(|error| sentence(&error))?;
                Ok(Event::Changed)
            }),
            Command::Remove(id) => self.remove(id, false),
            Command::DeleteFile(id) => self.remove(id, true),
            Command::OpenFile(id) => self.spawn(async move {
                let download = engine.get(id).await.map_err(|error| sentence(&error))?;
                let file = download.path().ok_or("The file has no name yet.")?;
                open(move || oxihaul_platform::open_file(&file)).await
            }),
            Command::OpenFolder(id) => self.spawn(async move {
                let download = engine.get(id).await.map_err(|error| sentence(&error))?;
                // An unfinished file has another name, so only its folder opens.
                let file = download.path().filter(|file| file.exists());
                open(move || match file {
                    Some(file) => oxihaul_platform::show_in_folder(&file),
                    None => oxihaul_platform::open_file(&download.folder),
                })
                .await
            }),
            Command::CopyLink(id) => self.spawn(async move {
                let link = engine.get(id).await.map_err(|error| sentence(&error))?.url;
                ui::run(move |ui| ui.copy(&link));
                Ok(Event::Changed)
            }),
            Command::PauseAll => self.spawn(async move {
                engine.pause_all().await.map_err(|error| sentence(&error))?;
                Ok(Event::Changed)
            }),
            Command::ResumeAll => {
                self.resume_where(|download| {
                    let stopped = matches!(
                        download.state,
                        State::Queued | State::Paused | State::Failed
                    );
                    stopped && !view::needs_restart(download.problem)
                })
                .await;
            }
            Command::Limit(limit) => engine.set_speed_limit(limit),
            // Handled by the caller.
            Command::Quit => {}
        }
    }

    fn react(&mut self, event: Event) {
        self.read_at = None;
        match event {
            Event::Changed => {}
            Event::Added(id) => {
                let id = i32::try_from(id).unwrap_or(i32::MAX);
                ui::run(move |ui| ui.choose(id));
            }
            Event::Failed(message) => {
                ui::run(move |ui| ui.show_notice(&message));
            }
            Event::Started(running) => {
                let id = running.id;
                let progress = running.progress();
                let received = progress.borrow().received;
                self.running.insert(
                    id,
                    Followed {
                        progress,
                        received,
                        since: Instant::now(),
                        speed: 0.0,
                    },
                );
                self.show_active();
                self.spawn(async move { Ok(Event::Ended(id, running.ended().await)) });
            }
            Event::Ended(id, progress) => {
                // It may have been started again already.
                if self
                    .running
                    .get(&id)
                    .is_some_and(|run| run.progress.borrow().ended)
                {
                    self.running.remove(&id);
                }
                self.show_active();
                if self.notifications
                    && let Some((title, text)) = notification(&progress)
                {
                    // Windows can take a moment to show it.
                    tokio::task::spawn_blocking(move || {
                        if let Err(error) = oxihaul_platform::notify(&title, &text) {
                            tracing::debug!("no notification: {error}");
                        }
                    });
                }
            }
        }
    }

    /// Runs something slow without holding up the interface.
    fn spawn(&self, work: impl Future<Output = Result<Event, String>> + Send + 'static) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let _ = events.send(work.await.unwrap_or_else(Event::Failed));
        });
    }

    fn start(&self, id: Id) {
        let engine = self.engine.clone();
        self.spawn(async move { start(&engine, id).await });
    }

    fn remove(&self, id: Id, delete_file: bool) {
        let engine = self.engine.clone();
        self.spawn(async move {
            let removed = engine.remove(id, delete_file).await;
            removed.map_err(|error| sentence(&error))?;
            Ok(Event::Changed)
        });
    }

    async fn resume_where(&self, wanted: impl Fn(&Download) -> bool) {
        match self.engine.list().await {
            Ok(downloads) => {
                for download in downloads.iter().filter(|download| wanted(download)) {
                    self.start(download.id);
                }
            }
            Err(error) => {
                let message = sentence(&error);
                ui::run(move |ui| ui.show_notice(&message));
            }
        }
    }

    fn show_active(&self) {
        let count = self.running.len();
        ui::run(move |ui| ui.show_active(count));
    }

    /// Sends the window everything that changed, as one batch.
    async fn show(&mut self) {
        if self.read_at.is_none_or(|at| at.elapsed() >= SLOW) {
            match self.engine.list().await {
                Ok(downloads) => self.downloads = downloads,
                Err(error) => tracing::error!("the list can't be read: {error}"),
            }
            self.read_at = Some(Instant::now());
        }
        let mut total = 0;
        let mut rows = Vec::with_capacity(self.downloads.len());
        let now = ZonedDateTime::now();
        // Newest first.
        for download in self.downloads.iter().rev() {
            let row = match self.running.get_mut(&download.id) {
                Some(run) => {
                    let progress = run.progress.borrow().clone();
                    let speed = run.measure(&progress);
                    total += speed;
                    view::row(download, Some(&progress), speed, &now)
                }
                None => view::row(download, None, 0, &now),
            };
            rows.push(row);
        }
        let speed = if total > 0 {
            format!("{}/s", view::bytes(total))
        } else {
            String::new()
        };
        let update = (rows, speed);
        if self.shown.as_ref() == Some(&update) {
            return;
        }
        let (rows, speed) = update.clone();
        self.shown = Some(update);
        ui::run(move |ui| ui.show_rows(rows, &speed));
    }
}

impl Followed {
    /// Bytes per second, smoothed so the number can be read.
    fn measure(&mut self, progress: &Progress) -> u64 {
        if progress.state != State::Downloading {
            self.speed = 0.0;
            return 0;
        }
        let seconds = self.since.elapsed().as_secs_f64();
        if seconds >= 0.2 {
            let now = progress.received.saturating_sub(self.received) as f64 / seconds;
            self.speed = if self.speed == 0.0 {
                now
            } else {
                // Old values fade out over about three seconds.
                now + (self.speed - now) * (-seconds / 3.0).exp()
            };
            (self.received, self.since) = (progress.received, Instant::now());
        }
        self.speed as u64
    }
}

async fn start(engine: &Engine, id: Id) -> Result<Event, String> {
    let running = engine.start(id).await.map_err(|error| sentence(&error))?;
    Ok(Event::Started(running))
}

/// Opens something on the user's screen, which can take a moment.
async fn open(work: impl FnOnce() -> io::Result<()> + Send + 'static) -> Result<Event, String> {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(())) => Ok(Event::Changed),
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            Err("It isn't there any more.".into())
        }
        Ok(Err(error)) => Err(sentence(&error)),
        Err(_) => Err("Something went wrong.".into()),
    }
}

/// What to tell the user about a download that ended, if anything.
fn notification(progress: &Progress) -> Option<(String, String)> {
    let name = progress.file_name.as_deref().unwrap_or("A download");
    if progress.state == State::Done {
        return Some(("Download finished".into(), name.into()));
    }
    // Without a problem, the user paused it.
    progress.problem?;
    let reason = progress
        .message
        .as_deref()
        .unwrap_or("Something went wrong.");
    Some(("Download stopped".into(), format!("{name}\n{reason}")))
}

/// Writes an error the way the window shows it.
fn sentence(error: &dyn std::error::Error) -> String {
    let text = error.to_string();
    // Some already are whole sentences.
    let mut letters = text.trim_end_matches('.').chars();
    match letters.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), letters.as_str()),
        None => "Something went wrong.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(state: State, problem: Option<Problem>) -> Progress {
        Progress {
            state,
            received: 0,
            size: None,
            file_name: Some("a.zip".into()),
            problem,
            message: problem.map(|_| "The disk is full.".into()),
            warning: None,
            ended: true,
        }
    }

    #[test]
    fn notifies_unless_the_user_paused_it() {
        let (title, text) = notification(&ended(State::Done, None)).unwrap();
        assert_eq!(
            (title.as_str(), text.as_str()),
            ("Download finished", "a.zip")
        );
        let full = ended(State::Paused, Some(Problem::DiskFull));
        let (_, text) = notification(&full).unwrap();
        assert_eq!(text, "a.zip\nThe disk is full.");
        assert_eq!(notification(&ended(State::Paused, None)), None);
    }

    #[test]
    fn errors_become_sentences() {
        let error = oxihaul_engine::Error::BadLink;
        assert_eq!(sentence(&error), "Only http and https links work.");
        let error = oxihaul_engine::Error::Refused("The server answered 404 Not Found.".into());
        assert_eq!(sentence(&error), "The server answered 404 Not Found.");
    }
}
