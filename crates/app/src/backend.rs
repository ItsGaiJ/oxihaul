//! Runs downloads for the interface. Lives on tokio's threads.
//!
//! While no window is open and nothing downloads, it only waits for commands,
//! so an idle app uses no processor time.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use jiff::ZonedDateTime;
use oxihaul_engine::{
    Category, Cookies, Download, Engine, Error, Id, NewDownload, Problem, Progress, Running,
    Settings, SiteRule, Sort, State,
};
use oxihaul_grabber::Url;
use oxihaul_media::{Fetch, Helper, Media, Page, Updates};
use oxihaul_protocol::{
    Answer, BrowserDownload, Format, FormatKind, LinkScan, PageScan, SiteChoice, StreamKind,
    VideoPage, VideoStream,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use crate::grab::{Grabber, Source};
use crate::results::Visit;
use crate::ui::{self, News, Question, Row, Ui};
use crate::update::{self, Version};
use crate::view;
use crate::words::{self, tr};

/// How often the window is updated while something downloads here.
const FAST: Duration = Duration::from_millis(250);
/// Longest wait for a server before a download goes back to the browser. The
/// extension waits a little longer.
const CATCHING: Duration = Duration::from_secs(8);
/// How often the database is read again, for changes by the command line.
const SLOW: Duration = Duration::from_secs(1);
/// Longest time that an installer may take to end this app.
const INSTALLING: Duration = Duration::from_secs(120);

/// What the user can do.
pub enum Command {
    /// A window opened and needs updates.
    Opened,
    Closed,
    /// Asks a server what is behind a link.
    Look(String),
    /// Downloads a link now, or when it's its turn in the queue.
    Add(NewDownload, When),
    /// The same for several, in this order.
    AddMany(Vec<NewDownload>, When),
    /// Looks for links in what someone pasted.
    Grab(Source),
    /// A part of the links on a page in the browser.
    ScanPage(PageScan, mpsc::Sender<Answer>),
    /// The browser wants to know what is behind a link.
    ScanLink(LinkScan, mpsc::Sender<Answer>),
    /// Asks the servers of links that a search found, by its number.
    CheckLinks(u64, Visit, Vec<(usize, Url)>),
    /// The window of the link grabber is closed.
    StopGrab,
    /// Takes over a download from the browser, if the server agrees. The answer
    /// must be followed by one of the next two.
    Catch(BrowserDownload, mpsc::Sender<Result<Id, String>>),
    /// Finds out what a page with a video offers.
    ListFormats(VideoPage, mpsc::Sender<Answer>),
    /// Downloads one of the formats from that list.
    StartMedia(VideoPage, String, mpsc::Sender<Answer>),
    /// The browser asks what happens to downloads from a site, or changes it.
    Site(SiteChoice, mpsc::Sender<Answer>),
    /// The browser wants the programs for video, or to know how far they are.
    /// The settings show the programs for video.
    ShowHelpers,
    /// Gets the newest version of one of them.
    GetHelper(Helper),
    /// Looks for newer versions of them.
    CheckHelpers,
    /// Gets those without which there are no videos.
    GetNeededHelpers,
    /// The browser knows that its download is here now.
    Keep(Id),
    /// The user wants a download from the browser, and its file in this folder.
    Accept(Id, PathBuf, Option<Id>),
    /// The browser went on without waiting for the answer.
    GiveBack(Id),
    /// How much room there is in a folder, and whether a file in the second one
    /// is on the same disk.
    LookForRoom(PathBuf, Option<PathBuf>),
    Save(Settings),
    SaveCategory(Category),
    RemoveCategory(Id),
    /// Saves a rule. Its site may have been another one before.
    SaveSite(SiteRule, Option<String>),
    RemoveSite(String),
    SetCategory(Id, Option<Id>),
    /// Starts it now, even if others have to wait.
    Resume(Id),
    /// Puts it before the others in the queue.
    QueueFirst(Id),
    ReplaceLink(Id, String),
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
    CheckUpdate,
    InstallUpdate(Version),
    OpenPage(&'static str),
    /// Opens a file that came with the app.
    OpenOwn(PathBuf),
    /// Pauses everything and ends the app.
    Quit,
    /// Ends the app. The next start goes on with its downloads.
    Suspend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Now,
    Queued,
}

/// What the user can make and change in the settings.
#[derive(Clone, Debug, Default)]
pub struct Lists {
    pub categories: Vec<Category>,
    pub sites: Vec<SiteRule>,
}

pub async fn lists(engine: &Engine) -> Result<Lists, Error> {
    Ok(Lists {
        categories: engine.categories().await?,
        sites: engine.site_rules().await?,
    })
}

/// What happened in one of the backend's own tasks.
enum Event {
    Added(Id),
    /// A download from the browser works, and this is where to say so.
    Caught(Caught, mpsc::Sender<Result<Id, String>>),
    Started(Running),
    /// The same, for a video that was chosen in the browser.
    FromVideo(Running),
    Ended(Id, Progress),
    /// Something waits in the queue.
    Queued,
    /// Something changed in the database.
    Changed,
    Failed(String),
}

struct Backend {
    engine: Engine,
    data_dir: PathBuf,
    events: UnboundedSender<Event>,
    grabber: Grabber,
    /// How many downloads run before those in the queue have to wait.
    at_once: u32,
    notifications: bool,
    window_open: bool,
    running: HashMap<Id, Followed>,
    /// Works, but the browser doesn't know yet that it can stop.
    caught: HashMap<Id, Caught>,
    /// The user is being asked about these, while they already download. Holds
    /// back what to say about the end of each.
    asking: HashMap<Id, Option<(String, String)>>,
    downloads: Vec<Download>,
    /// When `downloads` was read. `None` if it must be read again.
    read_at: Option<Instant>,
    /// What the window shows now.
    shown: Option<(Vec<Row>, String)>,
}

/// A download that just came from the browser.
struct Caught {
    running: Running,
    link: String,
    folder: PathBuf,
    category: Option<Id>,
    /// Whether the user wants to be asked about it.
    ask: bool,
    /// Whether its folder has room for it. If not, it hasn't begun.
    room: bool,
}

/// A download that runs in this process.
struct Followed {
    progress: watch::Receiver<Progress>,
    received: u64,
    since: Instant,
    speed: f64,
}

pub async fn run(
    engine: Engine,
    mut commands: UnboundedReceiver<Command>,
    settings: Settings,
    data_dir: PathBuf,
    notifications: bool,
) {
    engine.set_speed_limit(settings.speed_limit);
    engine.media().helpers().clean_up();
    tokio::spawn(follow_helpers(engine.media().clone()));
    let (sender, mut events) = unbounded_channel();
    let mut backend = Backend {
        engine,
        data_dir,
        events: sender,
        grabber: Grabber::default(),
        at_once: settings.at_once,
        notifications,
        window_open: false,
        running: HashMap::new(),
        caught: HashMap::new(),
        asking: HashMap::new(),
        downloads: Vec::new(),
        read_at: None,
        shown: None,
    };
    // Moving a large file to another disk can take minutes.
    let engine = backend.engine.clone();
    backend.spawn(async move {
        engine
            .finish_moves()
            .await
            .map_err(|error| sentence(&error))?;
        Ok(Event::Changed)
    });
    // Go on with what a crash or a shutdown of the computer interrupted.
    backend
        .queue_where(true, |download| {
            download.problem == Some(Problem::Interrupted)
        })
        .await;
    backend.run_queue().await;
    let suspend = loop {
        let wait = if backend.running.is_empty() {
            SLOW
        } else {
            FAST
        };
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Quit) | None => break false,
                Some(Command::Suspend) => break true,
                Some(command) => backend.obey(command).await,
            },
            Some(event) = events.recv() => {
                let next = matches!(event, Event::Ended(..) | Event::Queued);
                backend.react(event);
                if next {
                    backend.run_queue().await;
                }
            }
            () = sleep(wait), if backend.window_open => {}
        }
        if backend.window_open {
            backend.show().await;
        }
    };
    let stopped = if suspend {
        backend.engine.suspend().await
    } else {
        backend.engine.pause_all().await
    };
    if let Err(error) = stopped {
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
                engine.set_speed_limit(settings.speed_limit);
                let more = settings.at_once > self.at_once;
                self.at_once = settings.at_once;
                // The language may be another one.
                self.shown = None;
                if let Err(error) = engine.save_settings(settings).await {
                    let message = sentence(&error);
                    ui::run(move |ui| ui.show_notice(&message));
                }
                if more {
                    self.run_queue().await;
                }
            }
            Command::SaveCategory(category) => {
                let saved = engine.save_category(category).await;
                match saved {
                    Ok(id) => {
                        self.send_lists(move |ui| ui.choose_category_with(id)).await;
                    }
                    Err(error) => show_problem(&error),
                }
            }
            Command::RemoveCategory(id) => match engine.remove_category(id).await {
                Ok(()) => {
                    self.read_at = None;
                    self.send_lists(|ui| ui.choose_category(0)).await;
                }
                Err(error) => show_problem(&error),
            },
            Command::SaveSite(rule, before) => match engine.save_site_rule(rule).await {
                Ok(rule) => {
                    if let Some(before) = before.filter(|before| *before != rule.site)
                        && let Err(error) = engine.remove_site_rule(&before).await
                    {
                        show_problem(&error);
                    }
                    self.send_lists(move |ui| ui.choose_site_with(&rule.site))
                        .await;
                }
                Err(error) => show_problem(&error),
            },
            Command::RemoveSite(site) => match engine.remove_site_rule(&site).await {
                Ok(()) => self.send_lists(|ui| ui.choose_site(0)).await,
                Err(error) => show_problem(&error),
            },
            Command::Site(choice, reply) => {
                let SiteChoice { url, left } = choice;
                let changed = match left {
                    Some(left) => engine.leave_site(&url, left).await.map(Some),
                    None => Ok(None),
                };
                if let Ok(Some(site)) = &changed {
                    let site = site.clone();
                    self.send_lists(move |ui| ui.show_changed_site(&site)).await;
                }
                let now = match changed {
                    Ok(_) => engine.site_of(&url).await,
                    Err(error) => Err(error),
                };
                let _ = reply.send(match now {
                    Ok(rule) => Answer::Site {
                        site: rule.site,
                        left: rule.never_catch,
                    },
                    Err(error) => Answer::Failed {
                        message: sentence(&error),
                    },
                });
            }
            Command::SetCategory(id, category) => self.spawn(async move {
                let changed = engine.set_category(id, category).await;
                changed.map_err(|error| sentence(&error))?;
                Ok(Event::Changed)
            }),
            Command::Add(new, when) => {
                let events = self.events.clone();
                self.spawn(async move {
                    let id = engine.add(new).await.map_err(|error| sentence(&error))?;
                    let _ = events.send(Event::Added(id));
                    if when == When::Now {
                        return start(&engine, id).await;
                    }
                    let queued = engine.queue(&[id]).await;
                    queued.map_err(|error| sentence(&error))?;
                    Ok(Event::Queued)
                });
            }
            Command::AddMany(list, when) => {
                self.spawn(async move { add_many(&engine, list, when).await });
            }
            Command::Grab(source) => self.grabber.start(source),
            Command::ScanPage(part, reply) => {
                let _ = reply.send(self.grabber.take(part));
            }
            Command::ScanLink(link, reply) => {
                self.grabber.start(Source::Link(link));
                let _ = reply.send(Answer::Done);
            }
            Command::CheckLinks(number, visit, links) => {
                self.grabber.check(number, &visit, links);
            }
            Command::StopGrab => self.grabber.stop(),
            Command::Catch(download, reply) => {
                let events = self.events.clone();
                tokio::spawn(async move {
                    match catch(&engine, download).await {
                        Ok(caught) => drop(events.send(Event::Caught(caught, reply))),
                        Err(message) => {
                            tracing::info!("left a download to the browser: {message}");
                            let _ = events.send(Event::Changed);
                            let _ = reply.send(Err(words::sentence(&message)));
                        }
                    }
                });
            }
            Command::ListFormats(page, reply) => {
                let media = engine.media().clone();
                tokio::spawn(async move { reply.send(list_formats(&media, page).await) });
            }
            Command::StartMedia(page, choice, reply) => {
                let events = self.events.clone();
                tokio::spawn(async move {
                    let answer = match start_media(&engine, page, &choice).await {
                        Ok(running) => {
                            let _ = events.send(Event::Added(running.id));
                            let _ = events.send(Event::FromVideo(running));
                            Answer::Done
                        }
                        Err(message) => Answer::Failed {
                            message: words::sentence(&message),
                        },
                    };
                    reply.send(answer)
                });
            }
            Command::ShowHelpers => show_helpers(engine.media()),
            Command::GetHelper(helper) => {
                engine.media().fetch(vec![helper]);
            }
            Command::CheckHelpers => drop(engine.media().check()),
            Command::GetNeededHelpers => {
                let needed = engine.media().missing().unwrap_or_default();
                if !needed.is_empty() {
                    engine.media().fetch(needed);
                }
            }
            Command::Keep(id) => {
                if let Some(caught) = self.caught.remove(&id) {
                    let Caught { running, link, .. } = caught;
                    let (folder, category) = (caught.folder, caught.category);
                    let now = running.progress().borrow().clone();
                    self.react(Event::Added(id));
                    let question = Question {
                        id,
                        link,
                        name: now.file_name.unwrap_or_default(),
                        size: now.size,
                        folder,
                        category,
                        begun: caught.room,
                        new: true,
                    };
                    if !caught.room {
                        // The browser would only fill the same disk.
                        ui::run(move |ui| ui.ask(question));
                        return;
                    }
                    if caught.ask {
                        // It goes on in the meantime: the browser has let go of
                        // it, and some links work only once.
                        self.asking.insert(id, None);
                        ui::run(move |ui| ui.ask(question));
                    } else {
                        ui::run(move |ui| ui.show_started(id));
                    }
                    self.react(Event::Started(running));
                }
            }
            Command::Accept(id, folder, category) => {
                if let Some((title, text)) = self.asking.remove(&id).flatten() {
                    self.notify(title, text);
                }
                self.spawn(async move {
                    let chosen = engine.set_category(id, category).await;
                    chosen.map_err(|error| sentence(&error))?;
                    let moved = engine.set_folder(id, &folder).await;
                    moved.map_err(|error| sentence(&error))?;
                    let download = engine.get(id).await.map_err(|error| sentence(&error))?;
                    if had_no_room(&download) {
                        return start(&engine, id).await;
                    }
                    Ok(Event::Changed)
                });
            }
            Command::LookForRoom(folder, home) => {
                // Not in line with other work, because a disk may have to wake up.
                tokio::task::spawn_blocking(move || {
                    let room = oxihaul_platform::room(&folder).ok();
                    let home = home.and_then(|home| oxihaul_platform::room(&home).ok());
                    let same = room
                        .zip(home)
                        .is_some_and(|(room, home)| room.disk == home.disk);
                    let free = room.map(|room| room.free);
                    ui::run(move |ui| ui.show_room(&folder, free, same));
                });
            }
            Command::GiveBack(id) => {
                self.caught.remove(&id);
                self.remove(id, true);
            }
            Command::Resume(id) => self.spawn(async move {
                let download = engine.get(id).await.map_err(|error| sentence(&error))?;
                if had_no_room(&download) && !fits(&download).await {
                    let question = Question {
                        id,
                        name: download.likely_name(),
                        link: download.url,
                        size: download.size,
                        folder: download.folder,
                        category: download.category,
                        begun: false,
                        new: false,
                    };
                    ui::run(move |ui| ui.ask(question));
                    return Ok(Event::Changed);
                }
                start(&engine, id).await
            }),
            Command::QueueFirst(id) => self.spawn(async move {
                let queued = engine.queue_first(&[id]).await;
                queued.map_err(|error| sentence(&error))?;
                Ok(Event::Queued)
            }),
            Command::ReplaceLink(id, link) => self.spawn(async move {
                let replaced = engine.replace_link(id, link.trim()).await;
                replaced.map_err(|error| sentence(&error))?;
                start(&engine, id).await
            }),
            Command::Restart(id) => self.spawn(async move {
                engine.restart(id).await.map_err(|error| sentence(&error))?;
                start(&engine, id).await
            }),
            Command::Pause(id) => self.spawn(async move {
                engine.pause(id).await.map_err(|error| sentence(&error))?;
                Ok(Event::Changed)
            }),
            Command::Remove(id) => {
                self.asking.remove(&id);
                self.remove(id, false);
            }
            Command::DeleteFile(id) => {
                self.asking.remove(&id);
                self.remove(id, true);
            }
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
                self.queue_where(false, |download| {
                    let stopped = matches!(
                        download.state,
                        State::Queued | State::Paused | State::Failed
                    );
                    stopped && !download.waiting && !view::needs_restart(download.problem)
                })
                .await;
                self.run_queue().await;
            }
            Command::CheckUpdate => {
                tokio::spawn(async {
                    let news = match update::latest().await {
                        Ok(Some(version)) if version > Version::current() => {
                            News::Available(version)
                        }
                        Ok(Some(_)) => News::Newest,
                        Ok(None) => News::NoneYet,
                        Err(message) => News::Failed(message),
                    };
                    ui::run(move |ui| ui.show_news(news));
                });
            }
            Command::InstallUpdate(version) => {
                let data_dir = self.data_dir.clone();
                tokio::spawn(async move {
                    let news = match install(&data_dir, version).await {
                        Ok(()) => {
                            ui::run(|ui| ui.show_news(News::Installing));
                            // The installer ends this app long before.
                            sleep(INSTALLING).await;
                            News::Failed("The installer didn't start.".into())
                        }
                        Err(message) => News::Failed(message),
                    };
                    ui::run(move |ui| ui.show_news(news));
                });
            }
            Command::OpenPage(link) => {
                self.spawn(open(move || oxihaul_platform::open_page(link)));
            }
            Command::OpenOwn(file) => {
                self.spawn(open(move || oxihaul_platform::open_file(&file)));
            }
            // Handled by the caller.
            Command::Quit | Command::Suspend => {}
        }
    }

    fn react(&mut self, event: Event) {
        self.read_at = None;
        match event {
            Event::Changed | Event::Queued => {}
            Event::Added(id) => {
                let id = i32::try_from(id).unwrap_or(i32::MAX);
                ui::run(move |ui| ui.choose_new(id));
            }
            Event::Caught(caught, reply) => {
                let id = caught.running.id;
                self.caught.insert(id, caught);
                // Without a listener, the other side of this command has ended.
                let _ = reply.send(Ok(id));
            }
            Event::Failed(message) => {
                ui::run(move |ui| ui.show_notice(&message));
            }
            Event::FromVideo(running) => {
                let id = running.id;
                ui::run(move |ui| ui.show_started(id));
                self.react(Event::Started(running));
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
                let news = notification(&progress);
                if let Some(held) = self.asking.get_mut(&id) {
                    *held = news;
                } else if let Some((title, text)) = news {
                    self.notify(title, text);
                }
            }
        }
    }

    fn notify(&self, title: String, text: String) {
        if self.notifications {
            let title = words::sentence(&title);
            // Windows can take a moment to show it.
            tokio::task::spawn_blocking(move || {
                if let Err(error) = oxihaul_platform::notify(&title, &text) {
                    tracing::debug!("no notification: {error}");
                }
            });
        }
    }

    /// Runs something slow without holding up the interface.
    fn spawn(&self, work: impl Future<Output = Result<Event, String>> + Send + 'static) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let _ = events.send(work.await.unwrap_or_else(Event::Failed));
        });
    }

    fn remove(&self, id: Id, delete_file: bool) {
        let engine = self.engine.clone();
        self.spawn(async move {
            let removed = engine.remove(id, delete_file).await;
            removed.map_err(|error| sentence(&error))?;
            Ok(Event::Changed)
        });
    }

    /// Puts downloads in the queue, before or after what waits there already.
    async fn queue_where(&mut self, first: bool, wanted: impl Fn(&Download) -> bool) {
        self.read_at = None;
        let queued = async {
            let downloads = self.engine.list().await?;
            let ids: Vec<Id> = downloads
                .iter()
                .filter(|download| wanted(download))
                .map(|download| download.id)
                .collect();
            if first {
                self.engine.queue_first(&ids).await
            } else {
                self.engine.queue(&ids).await
            }
        };
        if let Err(error) = queued.await {
            let message = sentence(&error);
            ui::run(move |ui| ui.show_notice(&message));
        }
    }

    /// Starts what waits in the queue, if there's room.
    async fn run_queue(&mut self) {
        match self.engine.run_queue(self.at_once).await {
            Ok(started) => {
                for running in started {
                    self.react(Event::Started(running));
                }
            }
            Err(error) => {
                let message = sentence(&error);
                ui::run(move |ui| ui.show_notice(&message));
            }
        }
    }

    /// Shows changed lists, and then does something with them.
    async fn send_lists(&self, then: impl FnOnce(&Rc<Ui>) + Send + 'static) {
        match lists(&self.engine).await {
            Ok(lists) => {
                ui::run(move |ui| {
                    ui.show_lists(lists);
                    then(ui);
                });
            }
            Err(error) => show_problem(&error),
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

/// Shows in the settings why something there wasn't saved.
fn show_problem(error: &Error) {
    let message = sentence(error);
    ui::run(move |ui| ui.show_problem(&message));
}

/// Downloads a new version and starts its installer.
async fn install(data_dir: &Path, version: Version) -> Result<(), String> {
    let updater = oxihaul_platform::updater().ok_or("This copy can't replace itself.")?;
    let mut last = 0.0;
    let show = |loaded: f32| {
        if loaded - last >= 0.01 {
            last = loaded;
            ui::run(move |ui| ui.show_news(News::Loading(version, loaded)));
        }
    };
    let installer = update::download(data_dir, version, updater.file, show).await?;
    let started = tokio::task::spawn_blocking(move || updater.run(&installer)).await;
    match started {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(sentence(&error)),
        Err(_) => Err("Something went wrong.".into()),
    }
}

/// Whether a download stopped before it began, because its folder has no room.
fn had_no_room(download: &Download) -> bool {
    download.problem == Some(Problem::DiskFull) && !download.has_begun()
}

/// Whether a download has room in its folder now, as far as anyone knows.
async fn fits(download: &Download) -> bool {
    let (folder, size) = (download.folder.clone(), download.size);
    let look = move || match (oxihaul_platform::room(&folder), size) {
        (Ok(room), Some(size)) => size <= room.free,
        _ => true,
    };
    tokio::task::spawn_blocking(look).await.unwrap_or(true)
}

async fn start(engine: &Engine, id: Id) -> Result<Event, String> {
    let running = engine.start(id).await.map_err(|error| sentence(&error))?;
    Ok(Event::Started(running))
}

/// Adds downloads and puts them in the queue: before the others, or after them. One
/// alone starts at once, as from the window for a new download.
async fn add_many(engine: &Engine, list: Vec<NewDownload>, when: When) -> Result<Event, String> {
    let mut ids = Vec::new();
    let mut problem = None;
    for new in list {
        match engine.add(new).await {
            Ok(id) => ids.push(id),
            // The others may still work.
            Err(error) => problem = Some(sentence(&error)),
        }
    }
    if let (When::Now, [id], None) = (when, ids.as_slice(), &problem) {
        return start(engine, *id).await;
    }
    let queued = match when {
        When::Now => engine.queue_first(&ids).await,
        When::Queued => engine.queue(&ids).await,
    };
    queued.map_err(|error| sentence(&error))?;
    if let Some(problem) = problem {
        ui::run(move |ui| ui.show_notice(&problem));
    }
    Ok(Event::Queued)
}

async fn list_formats(media: &Media, page: VideoPage) -> Answer {
    let failed = |message: &str| Answer::Failed {
        message: words::sentence(message),
    };
    match media.missing() {
        None => return failed("Videos can't be downloaded on this system."),
        Some(missing) if !missing.is_empty() => {
            if let Fetch::Running { received, size } = &*media.fetching().borrow() {
                return Answer::Getting {
                    percent: percent(*received, *size),
                };
            }
            return Answer::NeedsHelpers;
        }
        Some(_) => {}
    }
    let nothing_played = page.media_url.is_none() && page.streams.is_empty();
    let listing = match media.list(&place(page)).await {
        Ok(listing) => listing,
        Err(error) => {
            tracing::info!("no formats: {error}");
            // Many players load nothing before that.
            return match error {
                oxihaul_media::Error::NothingFound if nothing_played => failed(
                    "There is nothing to download yet. Play the video for a moment, then try again.",
                ),
                _ => failed(&error.to_string()),
            };
        }
    };
    let formats = listing.choices.iter().map(|choice| Format {
        id: choice.id.clone(),
        kind: match choice.kind {
            oxihaul_media::Kind::Video => FormatKind::Video,
            oxihaul_media::Kind::Audio => FormatKind::Audio,
            oxihaul_media::Kind::Mp3 => FormatKind::Mp3,
        },
        height: choice.height,
        frames: choice.frames,
        extension: choice.extension.clone(),
        size: choice.size,
        about: choice.about,
        bitrate: choice.bitrate,
    });
    Answer::Formats {
        formats: formats.collect(),
    }
}

fn place(page: VideoPage) -> Page {
    Page {
        url: page.url,
        referer: page.referer,
        media_url: page.media_url,
        streams: page.streams.into_iter().map(stream).collect(),
        title: page.title,
    }
}

fn stream(stream: VideoStream) -> oxihaul_media::Stream {
    oxihaul_media::Stream {
        kind: match stream.kind {
            StreamKind::Playlist => oxihaul_media::StreamKind::Playlist,
            StreamKind::File => oxihaul_media::StreamKind::File,
            StreamKind::Pieces => oxihaul_media::StreamKind::Pieces,
        },
        links: stream.links,
        size: stream.size,
        referer: stream.referer,
        origin: stream.origin,
        user_agent: stream.user_agent,
    }
}

/// Starts one of the formats of a page. The click in the menu was the answer to
/// every question, so this asks nothing more.
async fn start_media(engine: &Engine, page: VideoPage, choice: &str) -> Result<Running, String> {
    let listing = engine.media().list(&place(page)).await;
    let listing = listing.map_err(|error| error.to_string())?;
    let choice = listing
        .choice(choice)
        .ok_or("The site no longer offers this format.")?;
    let settings = engine.settings().await.map_err(|error| sentence(&error))?;
    let new = NewDownload {
        page_url: listing.referer.clone(),
        file_name: Some(listing.file_name(choice)),
        sort: Sort::Folder,
        media: Some(choice.recipe.clone()),
        ..NewDownload::new(&listing.link, usual_folder(&settings)?)
    };
    let id = engine.add(new).await.map_err(|error| sentence(&error))?;
    engine.start(id).await.map_err(|error| sentence(&error))
}

/// At most 99, because the last file still has to be unpacked.
pub fn percent(received: u64, size: u64) -> u32 {
    (received * 100 / size.max(1)).min(99) as u32
}

/// Keeps the settings up to date while the programs are downloaded.
async fn follow_helpers(media: std::sync::Arc<Media>) {
    let (mut fetching, mut updates) = (media.fetching(), media.updates());
    loop {
        let changed = tokio::select! {
            changed = fetching.changed() => changed,
            changed = updates.changed() => changed,
        };
        if changed.is_err() {
            return;
        }
        if let Fetch::Failed(message) = &*fetching.borrow_and_update() {
            tracing::warn!("no programs for video: {message}");
        }
        if let Updates::Failed(message) = &*updates.borrow_and_update() {
            tracing::warn!("no news about the programs for video: {message}");
        }
        show_helpers(&media);
        sleep(FAST).await;
    }
}

fn show_helpers(media: &Media) {
    let found = Helper::ALL.map(|helper| (helper, media.helpers().find(helper)));
    let megabytes = |helper: Helper| helper.file().map_or(0, |file| file.megabytes);
    let needed = media.missing().unwrap_or_default();
    let needed = needed.into_iter().map(megabytes).sum();
    let fetch = media.fetching().borrow().clone();
    let updates = media.updates().borrow().clone();
    ui::run(move |ui| ui.show_helpers(&found, needed, &fetch, &updates));
}

fn usual_folder(settings: &Settings) -> Result<PathBuf, String> {
    match &settings.folder {
        Some(folder) => Ok(folder.clone()),
        None => oxihaul_platform::downloads_dir().map_err(|error| sentence(&error)),
    }
}

/// Starts a download from the browser, and waits until its server has given the
/// same file as to the browser. Otherwise nothing is left of it.
async fn catch(engine: &Engine, download: BrowserDownload) -> Result<Caught, String> {
    // Before its server hears anything: some links work only once.
    let (name, said) = (&download.file_name, &download.disposition);
    let shown = download.shown_url.as_deref();
    let left = engine
        .is_left_to_browser(&download.url, name.as_deref(), said.as_deref(), shown)
        .await;
    if !download.chosen && left.map_err(|error| sentence(&error))? {
        return Err("The settings leave this download to the browser.".into());
    }
    let settings = engine.settings().await.map_err(|error| sentence(&error))?;
    let folder = usual_folder(&settings)?;
    let link = download.url.clone();
    let new = NewDownload {
        page_url: download.page_url,
        cookies: download.cookies.map(Cookies::new),
        user_agent: download.user_agent,
        file_name: download.file_name,
        sort: Sort::Folder,
        ..NewDownload::new(download.url, folder)
    };
    let id = engine.add(new).await.map_err(|error| sentence(&error))?;
    let problem = match engine.start(id).await {
        Ok(running) => match timeout(CATCHING, works(&running, download.size)).await {
            Ok(Ok(room)) => match engine.get(id).await {
                Ok(sorted) => {
                    return Ok(Caught {
                        running,
                        link,
                        folder: sorted.folder,
                        category: sorted.category,
                        ask: !settings.start_without_asking,
                        room,
                    });
                }
                Err(error) => sentence(&error),
            },
            Ok(Err(problem)) => problem,
            Err(_) => "The server didn't answer in time.".into(),
        },
        Err(error) => sentence(&error),
    };
    if let Err(error) = engine.remove(id, true).await {
        tracing::warn!(id, "a refused download is still in the list: {error}");
    }
    Err(problem)
}

/// Waits for the first data of a download. Returns whether there is room for it.
async fn works(running: &Running, size: Option<u64>) -> Result<bool, String> {
    let mut progress = running.progress();
    let now = progress
        .wait_for(|now| now.ended || !matches!(now.state, State::Queued | State::Connecting))
        .await
        .map_err(|_| "Something went wrong.")?;
    let room = match now.state {
        State::Downloading | State::Finishing | State::Done => true,
        State::Paused if now.problem == Some(Problem::DiskFull) => false,
        // The browser already has a connection that works.
        State::WaitingToRetry => return Err("The server didn't answer well at once.".into()),
        _ => {
            let message = now.message.clone();
            return Err(message.unwrap_or_else(|| "Something went wrong.".into()));
        }
    };
    // For example a page that asks to log in.
    if size.is_some() && now.size.is_some() && size != now.size {
        return Err("The server sent another file than to the browser.".into());
    }
    Ok(room)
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
    let name = progress.file_name.clone();
    let name = name.unwrap_or_else(|| tr("A download"));
    if progress.state == State::Done {
        return Some(("Download finished".into(), name));
    }
    // Without a problem, the user paused it.
    progress.problem?;
    let reason = progress
        .message
        .as_deref()
        .unwrap_or("Something went wrong.");
    let reason = words::sentence(reason);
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
