//! The tray icon and the window. Everything here runs on the main thread,
//! except [`run`], which brings other threads' work to it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use oxihaul_engine::{Id, Preview, Settings};
use oxihaul_protocol::{Answer, Request};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize,
    PlatformError, SharedString, Timer, TimerMode, VecModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::Command;
use crate::view;

#[allow(unreachable_pub)]
mod made {
    slint::include_modules!();
}
pub use made::{Action, Row, Tone};
use made::{AddWindow, Appearance, Bar, LimitChoice, MainWindow, SettingsWindow, Tray};

/// Bytes per second, and how the menus show them.
const LIMITS: [(&str, Option<u64>); 7] = [
    ("None", None),
    ("256 KB/s", Some(256 << 10)),
    ("512 KB/s", Some(512 << 10)),
    ("1 MB/s", Some(1 << 20)),
    ("2 MB/s", Some(2 << 20)),
    ("5 MB/s", Some(5 << 20)),
    ("10 MB/s", Some(10 << 20)),
];

/// How long a link must stay the same before its server is asked.
const TYPING: Duration = Duration::from_millis(400);
/// How many characters of a folder fit in the small windows.
const PATH_LENGTH: usize = 30;
/// The height of the main window's title bar.
const BAR_HEIGHT: f32 = 30.0;

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

pub struct Ui {
    commands: UnboundedSender<Command>,
    tray: Option<Tray>,
    /// Exists only while it is open.
    window: RefCell<Option<Window>>,
    /// These two belong to the window and close with it.
    adding: RefCell<Option<Adding>>,
    settings_window: RefCell<Option<SettingsWindow>>,
    /// The question that is open now. It doesn't need the window.
    asking: RefCell<Option<Asking>>,
    /// The next ones, so a page can't cover the screen with windows.
    questions: RefCell<VecDeque<Question>>,
    /// Where the window was when it closed, and its size.
    place: Cell<Option<(PhysicalPosition, PhysicalSize)>>,
    /// Index into [`LIMITS`].
    limit: Cell<usize>,
    settings: RefCell<Settings>,
    /// Whether the system's window for choosing a folder is open.
    picking: Cell<bool>,
    /// The link that was added last, so it isn't started twice by mistake.
    last_link: RefCell<String>,
    quitting: Cell<bool>,
}

/// The window for a new download.
struct Adding {
    main: AddWindow,
    folder: RefCell<PathBuf>,
    /// The link its server was asked about.
    asked: RefCell<String>,
    /// Waits until the user stops typing.
    typing: Timer,
}

/// Whether the user wants a file from the browser, and where. It downloads in
/// the meantime.
pub struct Question {
    pub id: Id,
    pub link: String,
    pub name: String,
    pub size: Option<u64>,
}

struct Asking {
    main: AddWindow,
    id: Id,
    folder: RefCell<PathBuf>,
}

struct Window {
    main: MainWindow,
    rows: Rc<VecModel<Row>>,
    chosen: Cell<i32>,
}

/// Creates the tray icon. Call it once, on the main thread.
pub fn start(commands: UnboundedSender<Command>, settings: Settings) -> Result<(), PlatformError> {
    let tray = match Tray::new() {
        Ok(tray) => Some(tray),
        Err(error) => {
            tracing::warn!("no tray icon: {error}");
            None
        }
    };
    let ui = Rc::new(Ui {
        commands,
        tray,
        window: RefCell::default(),
        adding: RefCell::default(),
        settings_window: RefCell::default(),
        asking: RefCell::default(),
        questions: RefCell::default(),
        place: Cell::default(),
        limit: Cell::new(0),
        settings: RefCell::new(settings),
        picking: Cell::new(false),
        last_link: RefCell::default(),
        quitting: Cell::new(false),
    });
    ui.connect_tray();
    ui.show_limits();
    ui.show_autostart();
    UI.set(Some(ui));
    Ok(())
}

/// Removes the tray icon and the window.
pub fn stop() {
    UI.set(None);
}

pub fn open() -> Result<(), PlatformError> {
    match UI.with_borrow(Clone::clone) {
        Some(ui) => ui.open(),
        None => Ok(()),
    }
}

/// Runs something on the main thread soon. Returns whether that is possible.
pub fn run(work: impl FnOnce(&Rc<Ui>) + Send + 'static) -> bool {
    slint::invoke_from_event_loop(move || {
        if let Some(ui) = UI.with_borrow(Clone::clone) {
            work(&ui);
        }
    })
    .is_ok()
}

impl Ui {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Does what another program asked for.
    pub fn answer(self: &Rc<Self>, request: Request) -> Answer {
        if self.quitting.get() {
            return Answer::Quitting;
        }
        match request {
            Request::Show => {
                if let Err(error) = self.open() {
                    return Answer::Failed {
                        message: format!("The window can't be opened: {error}"),
                    };
                }
            }
            Request::Close => self.close(),
            Request::PauseAll => self.send(Command::PauseAll),
            Request::ResumeAll => self.send(Command::ResumeAll),
            Request::Quit => {
                self.quit();
                return Answer::Quitting;
            }
            // Answered without the interface.
            Request::Hello | Request::AddDownload(_) => {
                return Answer::Failed {
                    message: "This isn't for the window.".into(),
                };
            }
        }
        Answer::Done
    }

    /// Opens the window, or brings it to the front.
    pub fn open(self: &Rc<Self>) -> Result<(), PlatformError> {
        if self.quitting.get() {
            return Ok(());
        }
        if self.window.borrow().is_none() {
            let window = self.create()?;
            window.main.show()?;
            self.window.replace(Some(window));
            self.show_limits();
            self.send(Command::Opened);
        }
        if let Some(window) = &*self.window.borrow() {
            focus(&window.main);
        }
        Ok(())
    }

    fn create(self: &Rc<Self>) -> Result<Window, PlatformError> {
        let main = MainWindow::new()?;
        main.set_appearance(self.appearance());
        let rows = Rc::new(VecModel::default());
        main.set_rows(ModelRc::from(rows.clone()));
        if let Some((position, size)) = self.place.get() {
            main.window().set_position(position);
            main.window().set_size(size);
        }
        main.window().on_close_requested(self.action(|ui| {
            ui.close();
            CloseRequestResponse::HideWindow
        }));
        main.on_choose(self.action_with(|ui, id| ui.choose(id)));
        main.on_add_link(self.action(|ui| ui.add_link()));
        main.on_open_settings(self.action(|ui| ui.open_settings()));
        main.on_pause(self.action_with(|ui, id: i32| ui.send(Command::Pause(id.into()))));
        main.on_resume(self.action_with(|ui, id: i32| ui.send(Command::Resume(id.into()))));
        main.on_restart(self.action_with(|ui, id: i32| ui.send(Command::Restart(id.into()))));
        main.on_remove(self.action_with(|ui, id: i32| {
            ui.send(Command::Remove(id.into()));
            ui.stop_asking_about(id.into());
        }));
        main.on_delete_file(self.action_with(|ui, id: i32| {
            ui.send(Command::DeleteFile(id.into()));
            ui.stop_asking_about(id.into());
        }));
        main.on_open_file(self.action_with(|ui, id: i32| ui.send(Command::OpenFile(id.into()))));
        main.on_open_folder(self.action_with(|ui, id: i32| {
            ui.send(Command::OpenFolder(id.into()));
        }));
        main.on_copy_link(self.action_with(|ui, id: i32| ui.send(Command::CopyLink(id.into()))));
        main.on_pause_all(self.action(|ui| ui.send(Command::PauseAll)));
        main.on_resume_all(self.action(|ui| ui.send(Command::ResumeAll)));
        main.on_set_limit(self.action_with(|ui, index| ui.set_limit(index)));
        main.on_quit(self.action(|ui| ui.quit()));
        Ok(Window {
            main,
            rows,
            chosen: Cell::new(0),
        })
    }

    fn connect_tray(self: &Rc<Self>) {
        let Some(tray) = &self.tray else {
            return;
        };
        tray.on_open_window(self.action(|ui| ui.open_from_menu()));
        tray.on_add_link(self.action(|ui| {
            ui.open_from_menu();
            ui.add_link();
        }));
        tray.on_pause_all(self.action(|ui| ui.send(Command::PauseAll)));
        tray.on_resume_all(self.action(|ui| ui.send(Command::ResumeAll)));
        tray.on_set_limit(self.action_with(|ui, index| ui.set_limit(index)));
        tray.on_set_autostart(self.action_with(|ui, on| ui.set_autostart(on)));
        tray.on_quit(self.action(|ui| ui.quit()));
    }

    /// Makes a callback that doesn't keep the interface alive.
    fn action<R: Default>(
        self: &Rc<Self>,
        work: impl Fn(&Rc<Self>) -> R + 'static,
    ) -> impl Fn() -> R + 'static {
        let ui = Rc::downgrade(self);
        move || ui.upgrade().map(|ui| work(&ui)).unwrap_or_default()
    }

    fn action_with<T>(
        self: &Rc<Self>,
        work: impl Fn(&Rc<Self>, T) + 'static,
    ) -> impl Fn(T) + 'static {
        let ui = Rc::downgrade(self);
        move |value| {
            if let Some(ui) = ui.upgrade() {
                work(&ui, value);
            }
        }
    }

    fn open_from_menu(self: &Rc<Self>) {
        if let Err(error) = self.open() {
            tracing::error!("the window can't be opened: {error}");
        }
    }

    /// Closes the window and frees its memory. Downloads don't notice.
    fn close(&self) {
        let Some(window) = self.window.take() else {
            return;
        };
        self.close_adding();
        self.close_settings();
        self.send(Command::Closed);
        let shown = window.main.window();
        if !shown.is_minimized() && !shown.is_maximized() {
            self.place.set(Some((shown.position(), shown.size())));
        }
        discard(window.main);
    }

    fn quit(&self) {
        if !self.quitting.replace(true) {
            self.close();
            // Unanswered questions change nothing: those downloads stay.
            self.questions.take();
            if let Some(asking) = self.asking.take() {
                discard(asking.main);
            }
            self.send(Command::Quit);
        }
    }

    fn set_limit(&self, index: i32) {
        let index = usize::try_from(index).unwrap_or(0);
        if let Some((_, limit)) = LIMITS.get(index) {
            self.limit.set(index);
            self.send(Command::Limit(*limit));
        }
        self.show_limits();
    }

    /// Gives the menus a new list each time: clicking an item changes its own
    /// mark for good.
    fn show_limits(&self) {
        let choices = || {
            let choice = |(index, (title, _)): (usize, &(&str, _))| LimitChoice {
                title: (*title).into(),
                chosen: index == self.limit.get(),
            };
            ModelRc::new(VecModel::from_iter(LIMITS.iter().enumerate().map(choice)))
        };
        if let Some(tray) = &self.tray {
            tray.set_limits(choices());
        }
        if let Some(window) = &*self.window.borrow() {
            window.main.set_limits(choices());
        }
    }

    /// Starts the link on the clipboard, or opens the window for a new
    /// download.
    fn add_link(self: &Rc<Self>) {
        let Some(copied) = self
            .window
            .borrow()
            .as_ref()
            .map(|window| window.main.invoke_pasted())
        else {
            return;
        };
        let link = Some(copied.trim()).filter(|text| view::is_link(text));
        let start = self.settings.borrow().start_without_asking;
        match link {
            // The same link again is more likely an old one, still copied.
            Some(link) if start && *self.last_link.borrow() != link => {
                self.add(link, self.folder());
            }
            _ => {
                if let Err(error) = self.open_adding(link.unwrap_or_default()) {
                    self.show_notice(&format!("The window can't be opened: {error}"));
                }
            }
        }
    }

    fn add(&self, link: &str, folder: PathBuf) {
        self.last_link.replace(link.into());
        self.send(Command::Add(link.into(), folder));
    }

    fn open_adding(self: &Rc<Self>, link: &str) -> Result<(), PlatformError> {
        if self.adding.borrow().is_none() {
            let main = AddWindow::new()?;
            main.set_appearance(self.appearance());
            main.window().on_close_requested(self.action(|ui| {
                ui.close_adding();
                CloseRequestResponse::HideWindow
            }));
            main.on_link_edited(self.action(|ui| ui.link_edited(TYPING)));
            main.on_download(self.action(|ui| ui.download()));
            main.on_pick_folder(self.action(|ui| {
                if let Some(adding) = &*ui.adding.borrow() {
                    let start = adding.folder.borrow().clone();
                    ui.pick_folder(&adding.main, &start, |ui, folder| {
                        if let Some(adding) = &*ui.adding.borrow() {
                            adding.show_folder(folder);
                        }
                    });
                }
            }));
            main.set_stop_asking(self.settings.borrow().start_without_asking);
            self.show_over_main(&main, main.get_wanted_width(), main.get_wanted_height());
            let adding = Adding {
                main,
                folder: RefCell::default(),
                asked: RefCell::default(),
                typing: Timer::default(),
            };
            adding.show_folder(self.folder());
            self.adding.replace(Some(adding));
        }
        if let Some(adding) = &*self.adding.borrow() {
            // Keep what the user typed, unless there is something better.
            if !link.is_empty() {
                adding.main.set_link(link.into());
            }
            adding.main.invoke_take_focus();
            focus(&adding.main);
        }
        self.link_edited(Duration::ZERO);
        Ok(())
    }

    fn close_adding(&self) {
        if let Some(adding) = self.adding.take() {
            discard(adding.main);
        }
    }

    /// Asks the server about a new link, once the user has stopped typing.
    fn link_edited(self: &Rc<Self>, wait: Duration) {
        let adding = self.adding.borrow();
        let Some(adding) = &*adding else {
            return;
        };
        let link = adding.main.get_link();
        let link = link.trim();
        if *adding.asked.borrow() == link && !link.is_empty() {
            return;
        }
        // An answer about the old link no longer counts.
        adding.asked.take();
        adding.typing.stop();
        let good = view::is_link(link);
        adding.main.set_ready(good);
        let note = if good {
            "Asking the server…"
        } else if link.is_empty() {
            "Its name and size will show here."
        } else {
            "Only http and https links work."
        };
        adding.show_note(note, false);
        if good {
            let link = link.to_owned();
            let ui = Rc::downgrade(self);
            let ask = move || {
                let Some(ui) = ui.upgrade() else {
                    return;
                };
                if let Some(adding) = &*ui.adding.borrow() {
                    adding.asked.replace(link.clone());
                    ui.send(Command::Look(link.clone()));
                }
            };
            adding.typing.start(TimerMode::SingleShot, wait, ask);
        }
    }

    /// Shows what a server said about a link, if that's still the link.
    pub fn show_preview(&self, link: &str, answer: Result<Preview, String>) {
        let adding = self.adding.borrow();
        let Some(adding) = adding.as_ref().filter(|now| *now.asked.borrow() == link) else {
            return;
        };
        match answer {
            Ok(preview) => {
                adding.main.set_size(size_text(preview.size).into());
                adding.main.set_name(preview.file_name.into());
            }
            Err(problem) => adding.show_note(&problem, true),
        }
    }

    fn download(&self) {
        let Some((link, folder, start)) = self.adding.borrow().as_ref().map(|adding| {
            let folder = adding.folder.borrow().clone();
            (
                adding.main.get_link(),
                folder,
                adding.main.get_stop_asking(),
            )
        }) else {
            return;
        };
        self.close_adding();
        self.add(link.trim(), folder);
        if self.settings.borrow().start_without_asking != start {
            self.change_settings(|settings| settings.start_without_asking = start);
        }
    }

    /// Asks about a download from the browser, after the questions before it.
    pub fn ask(self: &Rc<Self>, question: Question) {
        self.questions.borrow_mut().push_back(question);
        self.ask_next();
    }

    fn ask_next(self: &Rc<Self>) {
        while self.asking.borrow().is_none() {
            let Some(question) = self.questions.borrow_mut().pop_front() else {
                return;
            };
            // The user may just have said not to ask again.
            if !self.settings.borrow().start_without_asking {
                match self.open_question(&question) {
                    Ok(()) => return,
                    Err(error) => tracing::error!("a question can't be shown: {error}"),
                }
            }
            self.send(Command::Accept(question.id, self.folder()));
        }
    }

    fn open_question(self: &Rc<Self>, question: &Question) -> Result<(), PlatformError> {
        let main = AddWindow::new()?;
        main.set_appearance(self.appearance());
        main.set_from_browser(true);
        main.set_link(question.link.as_str().into());
        main.set_name(question.name.as_str().into());
        main.set_size(size_text(question.size).into());
        main.set_ready(true);
        main.window().on_close_requested(self.action(|ui| {
            ui.refuse();
            CloseRequestResponse::HideWindow
        }));
        main.on_download(self.action(|ui| ui.accept()));
        main.on_pick_folder(self.action(|ui| {
            if let Some(asking) = &*ui.asking.borrow() {
                let (id, start) = (asking.id, asking.folder.borrow().clone());
                ui.pick_folder(&asking.main, &start, move |ui, folder| {
                    let asking = ui.asking.borrow();
                    if let Some(asking) = asking.as_ref().filter(|now| now.id == id) {
                        asking.show_folder(folder);
                    }
                });
            }
        }));
        let asking = Asking {
            main,
            id: question.id,
            folder: RefCell::default(),
        };
        asking.show_folder(self.folder());
        self.show_in_middle(&asking);
        self.asking.replace(Some(asking));
        Ok(())
    }

    /// Shows a question in the middle of the screen. It has no owner, because
    /// it must stay when the main window closes.
    fn show_in_middle(self: &Rc<Self>, asking: &Asking) {
        let (ui, id) = (Rc::downgrade(self), asking.id);
        let window = asking.main.clone_strong();
        let showing = slint::spawn_local(async move {
            // The first window of all takes the system a moment to make.
            let made = window.window().winit_window().await;
            let still_asking = ui
                .upgrade()
                .is_some_and(|ui| ui.asking.borrow().as_ref().is_some_and(|now| now.id == id));
            if !still_asking {
                return;
            }
            let screen = made
                .ok()
                .and_then(|made| made.current_monitor().or(made.primary_monitor()));
            if let Some(screen) = screen {
                let (start, size) = (screen.position(), screen.size());
                #[allow(clippy::cast_possible_truncation)]
                let pixels = |length: f32| (f64::from(length) * screen.scale_factor()) as i32;
                let x = size.width.cast_signed() - pixels(window.get_wanted_width());
                let y = size.height.cast_signed() - pixels(window.get_wanted_height());
                let place = PhysicalPosition::new(start.x + x / 2, start.y + y / 2);
                window.window().set_position(place);
            }
            if let Err(error) = window.show() {
                tracing::error!("a window can't be shown: {error}");
            }
            window.invoke_take_focus();
            focus(&window);
        });
        if let Err(error) = showing {
            tracing::error!("a question can't be shown: {error}");
        }
    }

    /// Keeps the download that was asked about.
    fn accept(self: &Rc<Self>) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        self.send(Command::Accept(asking.id, asking.folder.take()));
        if asking.main.get_stop_asking() {
            self.change_settings(|settings| settings.start_without_asking = true);
        }
        discard(asking.main);
        self.ask_next();
    }

    /// Throws away the download that was asked about.
    fn refuse(self: &Rc<Self>) {
        if let Some(asking) = self.asking.take() {
            self.send(Command::DeleteFile(asking.id));
            discard(asking.main);
            self.ask_next();
        }
    }

    /// Drops the question about a download that is gone.
    fn stop_asking_about(self: &Rc<Self>, id: Id) {
        self.questions
            .borrow_mut()
            .retain(|question| question.id != id);
        if let Some(asking) = self.asking.borrow_mut().take_if(|asking| asking.id == id) {
            discard(asking.main);
            self.ask_next();
        }
    }

    fn open_settings(self: &Rc<Self>) {
        if let Err(error) = self.try_open_settings() {
            self.show_notice(&format!("The settings can't be opened: {error}"));
        }
    }

    fn try_open_settings(self: &Rc<Self>) -> Result<(), PlatformError> {
        if self.settings_window.borrow().is_none() {
            let main = SettingsWindow::new()?;
            main.window().on_close_requested(self.action(|ui| {
                ui.close_settings();
                CloseRequestResponse::HideWindow
            }));
            main.on_pick_folder(self.action(|ui| {
                if let Some(main) = &*ui.settings_window.borrow() {
                    ui.pick_folder(main, &ui.folder(), |ui, folder| {
                        ui.change_settings(|settings| settings.folder = Some(folder));
                    });
                }
            }));
            main.on_set_start_without_asking(self.action_with(|ui, on| {
                ui.change_settings(|settings| settings.start_without_asking = on);
            }));
            main.on_set_autostart(self.action_with(|ui, on| ui.set_autostart(on)));
            main.on_set_appearance(self.action_with(|ui, chosen| {
                ui.change_settings(|settings| {
                    settings.appearance = match chosen {
                        Appearance::System => oxihaul_engine::Appearance::System,
                        Appearance::Light => oxihaul_engine::Appearance::Light,
                        Appearance::Dark => oxihaul_engine::Appearance::Dark,
                    };
                });
            }));
            self.settings_window.replace(Some(main));
            self.show_settings();
            self.show_autostart();
            if let Some(main) = &*self.settings_window.borrow() {
                self.show_over_main(main, main.get_wanted_width(), main.get_wanted_height());
            }
        }
        if let Some(main) = &*self.settings_window.borrow() {
            focus(main);
        }
        Ok(())
    }

    fn close_settings(&self) {
        if let Some(main) = self.settings_window.take() {
            discard(main);
        }
    }

    /// Shows a small window over the main one, where the user is looking.
    fn show_over_main(&self, small: &(impl ComponentHandle + 'static), width: f32, height: f32) {
        let window = self.window.borrow();
        let owner = window.as_ref().map(|window| &window.main);
        if let Some(owner) = owner {
            let scale = owner.window().scale_factor();
            #[allow(clippy::cast_possible_truncation)]
            let pixels = |length: f32| (length * scale) as i32;
            let (width, height) = (pixels(width), pixels(height));
            let (place, size) = (owner.window().position(), owner.window().size());
            let mut x = place.x + (size.width.cast_signed() - width) / 2;
            let mut y = place.y + pixels(BAR_HEIGHT);
            let screen = owner.window().with_winit_window(|window| {
                let screen = window.current_monitor()?;
                Some((screen.position(), screen.size()))
            });
            if let Some((start, size)) = screen.flatten() {
                let (right, bottom) = (size.width.cast_signed(), size.height.cast_signed());
                x = x.min(start.x + right - width).max(start.x);
                y = y.min(start.y + bottom - height).max(start.y);
            }
            small.window().set_position(PhysicalPosition::new(x, y));
        }
        let owner = owner.map(ComponentHandle::as_weak);
        let small = small.as_weak();
        // By then the system has made the window, still hidden. One that gets
        // its owner before it shows never flashes in the taskbar.
        Timer::single_shot(Duration::ZERO, move || {
            let Some(small) = small.upgrade() else {
                return;
            };
            if let Some(owner) = owner.and_then(|owner| owner.upgrade()) {
                // Where this isn't possible, it still opens in front.
                let _ = small.window().with_winit_window(|small| {
                    owner
                        .window()
                        .with_winit_window(|owner| oxihaul_platform::stay_above(small, owner))
                });
            }
            if let Err(error) = small.show() {
                tracing::error!("a window can't be shown: {error}");
            }
            focus(&small);
        });
    }

    /// Where new downloads go.
    fn folder(&self) -> PathBuf {
        let chosen = self.settings.borrow().folder.clone();
        chosen
            .or_else(|| oxihaul_platform::downloads_dir().ok())
            .unwrap_or_default()
    }

    /// Lets the user choose a folder, in the system's own window.
    fn pick_folder(
        self: &Rc<Self>,
        parent: &impl ComponentHandle,
        start: &Path,
        chosen: impl FnOnce(&Rc<Self>, PathBuf) + 'static,
    ) {
        if self.picking.replace(true) {
            return;
        }
        let choice = parent
            .window()
            .with_winit_window(|window| oxihaul_platform::pick_folder(window, start));
        let ui = Rc::downgrade(self);
        let waiting = slint::spawn_local(async move {
            let folder = match choice {
                Some(choice) => choice.await,
                None => None,
            };
            if let Some(ui) = ui.upgrade() {
                ui.picking.set(false);
                if let Some(folder) = folder {
                    chosen(&ui, folder);
                }
            }
        });
        if waiting.is_err() {
            self.picking.set(false);
        }
    }

    fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        self.send(Command::Save(self.settings.borrow().clone()));
        self.show_settings();
    }

    fn appearance(&self) -> Appearance {
        match self.settings.borrow().appearance {
            oxihaul_engine::Appearance::System => Appearance::System,
            oxihaul_engine::Appearance::Light => Appearance::Light,
            oxihaul_engine::Appearance::Dark => Appearance::Dark,
        }
    }

    fn show_settings(&self) {
        let appearance = self.appearance();
        if let Some(window) = &*self.window.borrow() {
            window.main.set_appearance(appearance);
        }
        if let Some(adding) = &*self.adding.borrow() {
            adding.main.set_appearance(appearance);
        }
        if let Some(asking) = &*self.asking.borrow() {
            asking.main.set_appearance(appearance);
        }
        if let Some(main) = &*self.settings_window.borrow() {
            main.set_appearance(appearance);
            main.set_folder(view::short_path(&self.folder(), PATH_LENGTH).into());
            main.set_start_without_asking(self.settings.borrow().start_without_asking);
        }
    }

    fn set_autostart(&self, on: bool) {
        if let Err(error) = oxihaul_platform::set_autostart(on) {
            self.show_notice(&format!("Starting at login can't be changed: {error}"));
        }
        self.show_autostart();
    }

    /// Hides the option on systems that don't support it.
    fn show_autostart(&self) {
        let setting = oxihaul_platform::autostart();
        let supported = !matches!(setting, Err(oxihaul_platform::Error::Unsupported(_)));
        let on = setting.unwrap_or(false);
        if let Some(tray) = &self.tray {
            tray.set_autostart_supported(supported);
            tray.set_autostart(on);
        }
        if let Some(main) = &*self.settings_window.borrow() {
            main.set_autostart_supported(supported);
            main.set_autostart(on);
        }
    }

    pub fn show_active(&self, count: usize) {
        if let Some(tray) = &self.tray {
            tray.set_active(i32::try_from(count).unwrap_or(i32::MAX));
        }
    }

    /// Shows an error in the window, if it's open.
    pub fn show_notice(&self, text: &str) {
        if let Some(window) = &*self.window.borrow() {
            window.main.set_notice(text.into());
        }
    }

    pub fn copy(&self, text: &str) {
        if let Some(window) = &*self.window.borrow() {
            window.main.invoke_copy(text.into());
        }
    }

    pub fn show_rows(&self, rows: Vec<Row>, speed: &str) {
        let window = self.window.borrow();
        let Some(window) = &*window else {
            return;
        };
        update(&window.rows, rows);
        window.main.set_total_speed(speed.into());
        window.main.set_loaded(true);
        window.show_chosen();
    }

    pub fn choose(&self, id: i32) {
        if let Some(window) = &*self.window.borrow() {
            window.chosen.set(id);
            // A new download appears with the next update.
            if window.rows.iter().any(|row| row.id == id) {
                window.show_chosen();
            }
        }
    }
}

impl Adding {
    fn show_folder(&self, folder: PathBuf) {
        self.main
            .set_folder(view::short_path(&folder, PATH_LENGTH).into());
        self.folder.replace(folder);
    }

    /// Shows something in place of a file's name and size.
    fn show_note(&self, note: &str, failed: bool) {
        self.main.set_name(SharedString::new());
        self.main.set_note(note.into());
        self.main.set_failed(failed);
    }
}

impl Asking {
    fn show_folder(&self, folder: PathBuf) {
        self.main
            .set_folder(view::short_path(&folder, PATH_LENGTH).into());
        self.folder.replace(folder);
    }
}

impl Window {
    /// Keeps the buttons in step with the chosen row. Without one, the first
    /// row is chosen.
    fn show_chosen(&self) {
        let row = self
            .rows
            .iter()
            .find(|row| row.id == self.chosen.get())
            .or_else(|| self.rows.row_data(0))
            .unwrap_or_default();
        let before = self.main.get_current();
        if before.id != row.id && self.main.get_bar() != Bar::None {
            // The question was about another download.
            self.main.set_bar(Bar::None);
        }
        self.chosen.set(row.id);
        if before != row {
            self.main.set_current(row);
        }
    }
}

fn size_text(size: Option<u64>) -> String {
    size.map_or_else(|| "Size not known".into(), view::bytes)
}

/// Brings a window to the front.
fn focus(window: &(impl ComponentHandle + 'static)) {
    let window = window.as_weak();
    // A new window can only take the focus once the system has shown it.
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(window) = window.upgrade() {
            window.window().set_minimized(false);
            window
                .window()
                .with_winit_window(|window| window.focus_window());
        }
    });
}

/// Hides a window and frees its memory. Later, because the window itself may be
/// asking.
fn discard(window: impl ComponentHandle + 'static) {
    Timer::single_shot(Duration::ZERO, move || {
        let _ = window.hide();
    });
}

/// Changes only the rows that are different, so only those are drawn again.
fn update(model: &VecModel<Row>, rows: Vec<Row>) {
    let same = model.row_count() == rows.len()
        && model.iter().zip(&rows).all(|(old, new)| old.id == new.id);
    if !same {
        model.set_vec(rows);
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}
