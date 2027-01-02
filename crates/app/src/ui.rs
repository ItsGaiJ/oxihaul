//! The tray icon and the window. Everything here runs on the main thread,
//! except [`run`], which brings other threads' work to it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use oxihaul_engine::{
    Category, DEFAULT_CONNECTIONS, Id, NewDownload, Place, Preview, Settings, SiteRule, Sort,
    tidy_types,
};
use oxihaul_media::{Fetch, Found, Helper, Updates};
use oxihaul_platform::Watch;
use oxihaul_protocol::{Answer, Request};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize,
    PlatformError, SharedString, Timer, TimerMode, VecModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::{Command, Lists, When, percent};
use crate::browser;
use crate::copied::Copied;
use crate::menu::{self, Deed, Item, Page, Spot};
use crate::update::{self, Version};
use crate::view;
use crate::words::{self, fill, sentence, tr};

mod grab;

#[allow(unreachable_pub)]
mod made {
    slint::include_modules!();
}
pub use made::{Action, Row, Tone};
use made::{
    AddWindow, Appearance, Bar, Choice, Entry, MainWindow, MenuWindow, Program, SettingsWindow,
    Tray, Update,
};

/// Bytes per second.
const LIMITS: [Option<u64>; 7] = [
    None,
    Some(256 << 10),
    Some(512 << 10),
    Some(1 << 20),
    Some(2 << 20),
    Some(5 << 20),
    Some(10 << 20),
];

/// The file with the licences of everything that Oxihaul is made from.
const LICENCES: &str = "THIRD-PARTY-LICENSES.html";

/// The place of the page about video in the settings.
const VIDEO_TAB: i32 = 4;

/// How long a link must stay the same before its server is asked.
const TYPING: Duration = Duration::from_millis(400);
/// How often to look whether a folder has more room now.
const ROOM: Duration = Duration::from_secs(2);
/// How many characters of a folder fit in the small windows.
const PATH_LENGTH: usize = 30;
/// The same for the settings of a category.
const SHORT_PATH_LENGTH: usize = 22;
/// The height of the main window's title bar.
const BAR_HEIGHT: f32 = 30.0;
/// The lines of a menu, and what is around them.
const MENU_WIDTH: f32 = 184.0;
const MENU_STEP: f32 = 23.0;
const MENU_LINE: f32 = 8.0;
const MENU_EDGE: f32 = 8.0;
/// Between the menu and its button, as for the lists of other buttons.
const MENU_GAP: f32 = 4.0;
/// How far a menu covers the one beside it.
const MENU_OVERLAP: f32 = 4.0;
/// Clear space around a menu's window, for the shadow.
const MENU_SHADOW: f32 = 10.0;
/// How long the pointer must rest on a line before the menu behind it opens. It also
/// gives the pointer time to cross other lines on its way there.
const MENU_REST: Duration = Duration::from_millis(200);
/// The focus goes from one menu to the other through a moment without any.
const FOCUS_MOVES: Duration = Duration::from_millis(50);
/// A press on the menu's button closes the menu, because it takes the focus
/// away. The click that follows this soon must not open it again.
const SAME_CLICK: Duration = Duration::from_millis(400);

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
    settings_window: RefCell<Option<SettingsOpen>>,
    menu: RefCell<Option<Menu>>,
    /// When the menu of the button closed by itself.
    menu_left: Cell<Option<Instant>>,
    /// Waits for the pointer to rest on a line of the menu.
    menu_rest: Timer,
    /// The question that is open now. It doesn't need the window.
    asking: RefCell<Option<Asking>>,
    /// The next ones, so a page can't cover the screen with windows.
    questions: RefCell<VecDeque<Question>>,
    /// Runs while one of these windows is open.
    room_timer: Timer,
    /// The link grabber doesn't need the window either.
    grabbing: RefCell<Option<grab::Grabbing>>,
    /// Links that were copied, if the user wants them counted.
    copied: RefCell<Copied>,
    /// The last text that came from here, which doesn't count.
    own_copy: RefCell<String>,
    clipboard_watch: RefCell<Option<Watch>>,
    hotkey_watch: RefCell<Option<Watch>>,
    settings: RefCell<Settings>,
    lists: RefCell<Lists>,
    /// Which downloads the window shows.
    filter: Cell<Filter>,
    /// What is known about a newer version.
    news: RefCell<Option<News>>,
    /// Whether the system's window for choosing a folder is open.
    picking: Cell<bool>,
    /// The link that was added last, so it isn't started twice by mistake.
    last_link: RefCell<String>,
    quitting: Cell<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Category(Id),
    /// Those without a category.
    Other,
}

/// What came of looking for a newer version, or of installing it.
#[derive(Clone, Debug)]
pub enum News {
    Checking,
    Newest,
    NoneYet,
    Available(Version),
    /// And how much of it is here, from 0 to 1.
    Loading(Version, f32),
    Installing,
    Failed(String),
}

/// The settings, and what is being changed there.
struct SettingsOpen {
    main: SettingsWindow,
    category: RefCell<Category>,
    /// The rule that is being changed. `None` for a new one.
    site: RefCell<Option<String>>,
}

/// The window for a new download.
struct Adding {
    main: AddWindow,
    /// What the user chose, if anything.
    folder: RefCell<Option<PathBuf>>,
    category: Cell<Option<Option<Id>>>,
    /// The link its server was asked about.
    asked: RefCell<String>,
    size: Cell<Option<u64>>,
    /// Waits until the user stops typing.
    typing: Timer,
}

/// Whether the user wants a file, and where.
pub struct Question {
    pub id: Id,
    pub link: String,
    pub name: String,
    pub size: Option<u64>,
    /// Where it is now.
    pub folder: PathBuf,
    pub category: Option<Id>,
    /// Whether it downloads in the meantime. Otherwise there is no room for it.
    pub begun: bool,
    /// Whether it just came from the browser, and goes away without a yes.
    pub new: bool,
}

/// The menu that is open.
struct Menu {
    /// `None` if it shows inside the main window.
    own: Option<MenuWindow>,
    page: Page,
    items: Vec<Item>,
    /// The download it was opened for. Another one may be chosen since.
    id: i32,
    spot: Spot,
    /// Where its window is, without the shadow.
    place: (i32, i32),
    /// Tells it from the menu that was open before.
    opened: Instant,
    beside: Option<Beside>,
}

/// The menu next to it, which belongs to one of its lines.
struct Beside {
    own: MenuWindow,
    items: Vec<Item>,
    line: usize,
}

struct Asking {
    main: AddWindow,
    id: Id,
    folder: RefCell<PathBuf>,
    category: Cell<Option<Id>>,
    /// Whether the user chose the folder, so it no longer follows the category.
    folder_chosen: Cell<bool>,
    size: Option<u64>,
    /// Where its file is already.
    home: Option<PathBuf>,
    new: bool,
}

struct Window {
    main: MainWindow,
    /// Every download, and those that show.
    all: RefCell<Vec<Row>>,
    rows: Rc<VecModel<Row>>,
    chosen: Cell<i32>,
}

/// Creates the tray icon. Call it once, on the main thread.
pub fn start(
    commands: UnboundedSender<Command>,
    settings: Settings,
    lists: Lists,
) -> Result<(), PlatformError> {
    let tray = match Tray::new() {
        Ok(tray) => Some(tray),
        Err(error) => {
            tracing::warn!("no tray icon: {error}");
            None
        }
    };
    apply_language();
    let ui = Rc::new(Ui {
        commands,
        tray,
        window: RefCell::default(),
        adding: RefCell::default(),
        settings_window: RefCell::default(),
        menu: RefCell::default(),
        menu_left: Cell::default(),
        menu_rest: Timer::default(),
        asking: RefCell::default(),
        room_timer: Timer::default(),
        questions: RefCell::default(),
        grabbing: RefCell::default(),
        copied: RefCell::default(),
        own_copy: RefCell::default(),
        clipboard_watch: RefCell::default(),
        hotkey_watch: RefCell::default(),
        settings: RefCell::new(settings),
        lists: RefCell::new(lists),
        filter: Cell::default(),
        news: RefCell::default(),
        picking: Cell::new(false),
        last_link: RefCell::default(),
        quitting: Cell::new(false),
    });
    ui.connect_tray();
    ui.show_limits();
    ui.show_autostart();
    if let Err(error) = ui.watch() {
        tracing::warn!("a setting has no effect: {error}");
    }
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
                        message: format!("The window can't be opened: {error}."),
                    };
                }
            }
            Request::SetUpVideo => {
                self.open_settings();
                if let Some(open) = &*self.settings_window.borrow() {
                    open.main.set_tab(VIDEO_TAB);
                }
            }
            Request::Close => self.close(),
            Request::PauseAll => self.send(Command::PauseAll),
            Request::ResumeAll => self.send(Command::ResumeAll),
            Request::Quit => {
                self.end(Command::Quit);
                return Answer::Quitting;
            }
            Request::Suspend => {
                self.end(Command::Suspend);
                return Answer::Quitting;
            }
            // Answered without the interface.
            Request::Hello
            | Request::Knock
            | Request::Site(_)
            | Request::AddDownload(_)
            | Request::ListFormats(_)
            | Request::StartMedia { .. }
            | Request::ScanPage(_)
            | Request::ScanLink(_) => {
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
            check_place(&window.main);
            self.window.replace(Some(window));
            self.show_limits();
            self.show_filters();
            self.send(Command::Opened);
        }
        if let Some(window) = &*self.window.borrow() {
            focus(&window.main);
        }
        Ok(())
    }

    fn create(self: &Rc<Self>) -> Result<Window, PlatformError> {
        let main = MainWindow::new()?;
        // Without a tray icon, this is the first one.
        apply_language();
        main.set_appearance(self.appearance());
        let rows = Rc::new(VecModel::default());
        main.set_rows(ModelRc::from(rows.clone()));
        if let Some(place) = self.settings.borrow().window {
            main.window()
                .set_position(PhysicalPosition::new(place.x, place.y));
            main.window()
                .set_size(PhysicalSize::new(place.width, place.height));
        }
        main.window().on_close_requested(self.action(|ui| {
            ui.close();
            CloseRequestResponse::HideWindow
        }));
        main.on_choose(self.action_with(|ui, id| ui.choose(id)));
        main.on_add_link(self.action(|ui| ui.add_link()));
        main.on_open_settings(self.action(|ui| ui.open_settings()));
        main.on_open_extension(
            self.action(|ui| ui.send(Command::OpenPage(browser::EXTENSION_PAGE))),
        );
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
        let ui = Rc::downgrade(self);
        main.on_replace_link(move |id, link| {
            if let Some(ui) = ui.upgrade() {
                ui.send(Command::ReplaceLink(id.into(), link.into()));
            }
        });
        main.on_set_filter(self.action_with(|ui, index| ui.set_filter(index)));
        let ui = Rc::downgrade(self);
        main.on_open_menu(move |right, top, height| {
            if let Some(ui) = ui.upgrade() {
                ui.open_menu(Page::Main, right, top - MENU_GAP, top + height + MENU_GAP);
            }
        });
        let ui = Rc::downgrade(self);
        main.on_open_row_menu(move |x, y| {
            if let Some(ui) = ui.upgrade() {
                ui.open_menu(Page::Download, x, y, y);
            }
        });
        main.on_menu_selected(self.action_with(|ui, index| ui.select(index)));
        Ok(Window {
            main,
            all: RefCell::default(),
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
        tray.on_open_grabber(self.action(|ui| ui.open_copied()));
        tray.on_pause_all(self.action(|ui| ui.send(Command::PauseAll)));
        tray.on_resume_all(self.action(|ui| ui.send(Command::ResumeAll)));
        tray.on_set_limit(self.action_with(|ui, index| ui.set_limit(index)));
        tray.on_set_autostart(self.action_with(|ui, on| ui.set_autostart(on)));
        tray.on_quit(self.action(|ui| ui.end(Command::Quit)));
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
        self.close_menu();
        self.close_adding();
        self.close_settings();
        self.send(Command::Closed);
        let shown = window.main.window();
        if !shown.is_minimized() && !shown.is_maximized() {
            let (at, size) = (shown.position(), shown.size());
            let place = Some(Place {
                x: at.x,
                y: at.y,
                width: size.width,
                height: size.height,
            });
            if self.settings.borrow().window != place {
                self.change_settings(|settings| settings.window = place);
            }
        }
        discard(window.main);
    }

    /// Ends the app with one of the two commands for that.
    fn end(&self, how: Command) {
        if !self.quitting.replace(true) {
            self.close();
            // Unanswered questions change nothing: those downloads stay.
            self.questions.take();
            self.close_grabber();
            if let Some(asking) = self.asking.take() {
                discard(asking.main);
            }
            self.send(how);
        }
    }

    fn set_limit(&self, index: i32) {
        if let Some(limit) = usize::try_from(index).ok().and_then(|i| LIMITS.get(i)) {
            self.change_settings(|settings| settings.speed_limit = *limit);
        }
        self.show_limits();
    }

    fn set_filter(&self, index: i32) {
        let categories = &self.lists.borrow().categories;
        let filter = match usize::try_from(index).unwrap_or(0) {
            0 => Filter::All,
            index => categories
                .get(index - 1)
                .map_or(Filter::Other, |category| Filter::Category(category.id)),
        };
        self.filter.set(filter);
        self.show_filters();
        self.show_filtered();
    }

    fn show_filters(&self) {
        let window = self.window.borrow();
        let Some(window) = &*window else {
            return;
        };
        window.main.set_filters(model(self.filter_choices()));
        window.main.set_filtered(self.filter.get() != Filter::All);
    }

    fn filter_choices(&self) -> Vec<Choice> {
        let filter = self.filter.get();
        let mut choices = vec![choice(tr("All"), filter == Filter::All)];
        for category in &self.lists.borrow().categories {
            let chosen = filter == Filter::Category(category.id);
            choices.push(choice(tr(&category.name), chosen));
        }
        choices.push(choice(tr("Other"), filter == Filter::Other));
        choices
    }

    /// Shows the downloads that the filter lets through.
    fn show_filtered(&self) {
        if let Some(window) = &*self.window.borrow() {
            let filter = self.filter.get();
            let mut rows = window.all.borrow().clone();
            rows.retain(|row| match filter {
                Filter::All => true,
                Filter::Category(id) => Id::from(row.category) == id,
                Filter::Other => row.category == 0,
            });
            update_rows(&window.rows, rows);
            window.show_chosen();
        }
    }

    /// The category at a place in a list that starts with none.
    fn category_at(&self, index: i32) -> Option<Id> {
        let index = usize::try_from(index).ok()?.checked_sub(1)?;
        let lists = self.lists.borrow();
        lists.categories.get(index).map(|category| category.id)
    }

    /// The folder of a category, or the usual one.
    fn folder_of(&self, category: Option<Id>) -> PathBuf {
        self.lists
            .borrow()
            .categories
            .iter()
            .find(|known| Some(known.id) == category)
            .and_then(|known| known.folder.clone())
            .unwrap_or_else(|| self.folder())
    }

    /// Gives the menus a new list each time: clicking an item changes its own
    /// mark for good.
    fn show_limits(&self) {
        let now = self.settings.borrow().speed_limit;
        let choices = || model(limit_choices(now));
        if let Some(tray) = &self.tray {
            tray.set_limits(choices());
        }
        if let Some(open) = &*self.settings_window.borrow() {
            open.main.set_limits(choices());
            open.main.set_limit(limit_text(now).into());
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
        // Several links, or a text that holds some.
        if self.grab_links_in(copied.trim()) {
            return;
        }
        let start = self.settings.borrow().start_without_asking;
        match link {
            // The same link again is more likely an old one, still copied.
            Some(link) if start && *self.last_link.borrow() != link => {
                let new = NewDownload {
                    sort: Sort::Folder,
                    ..NewDownload::new(link, self.folder())
                };
                self.add(new, When::Now);
            }
            _ => {
                if let Err(error) = self.open_adding(link.unwrap_or_default()) {
                    self.show_notice(&format!("The window can't be opened: {error}."));
                }
            }
        }
    }

    fn add(&self, new: NewDownload, when: When) {
        self.last_link.replace(new.url.clone());
        self.send(Command::Add(new, when));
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
            main.on_download(self.action(|ui| ui.download(When::Now)));
            main.on_queue(self.action(|ui| ui.download(When::Queued)));
            main.on_set_category(self.action_with(|ui, index| {
                let category = ui.category_at(index);
                if let Some(adding) = &*ui.adding.borrow() {
                    adding.category.set(Some(category));
                }
                ui.show_place();
            }));
            main.on_pick_folder(self.action(|ui| {
                if let Some(adding) = &*ui.adding.borrow() {
                    let start = ui.place_of(adding).1;
                    ui.pick_folder(&adding.main, &start, |ui, folder| {
                        if let Some(adding) = &*ui.adding.borrow() {
                            adding.folder.replace(Some(folder));
                        }
                        ui.show_place();
                    });
                }
            }));
            main.set_stop_asking(self.settings.borrow().start_without_asking);
            self.show_over_main(&main, main.get_wanted_width(), main.get_wanted_height());
            let adding = Adding {
                main,
                folder: RefCell::default(),
                category: Cell::default(),
                asked: RefCell::default(),
                size: Cell::default(),
                typing: Timer::default(),
            };
            self.adding.replace(Some(adding));
            self.show_place();
            self.watch_room();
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

    /// Where a new download would go: what the user chose, or what fits the
    /// name that its server gave.
    fn place_of(&self, adding: &Adding) -> (Option<Id>, PathBuf) {
        let name = adding.main.get_name();
        let category = adding.category.get().unwrap_or_else(|| {
            let lists = self.lists.borrow();
            let fits = lists.categories.iter().find(|one| one.fits(&name));
            fits.map(|category| category.id)
        });
        let folder = adding.folder.borrow().clone();
        (category, folder.unwrap_or_else(|| self.folder_of(category)))
    }

    /// Shows the category and the folder of the new download.
    fn show_place(&self) {
        if let Some(adding) = &*self.adding.borrow() {
            let (category, folder) = self.place_of(adding);
            let unknown = adding.category.get().is_none() && adding.main.get_name().is_empty();
            show_place(&adding.main, &self.lists.borrow(), category, &folder);
            if unknown {
                adding.main.set_category(tr("By file type").into());
                let mut choices = category_choices(&self.lists.borrow(), None);
                choices[0].chosen = false;
                adding.main.set_categories(model(choices));
            }
        }
        self.look_for_room();
    }

    /// Asks how much room there is where new downloads would go.
    fn look_for_room(&self) {
        if let Some(adding) = &*self.adding.borrow() {
            self.send(Command::LookForRoom(self.place_of(adding).1, None));
        }
        if let Some(asking) = &*self.asking.borrow() {
            let folder = asking.folder.borrow().clone();
            self.send(Command::LookForRoom(folder, asking.home.clone()));
        }
    }

    /// Asks again and again while someone may be making room.
    fn watch_room(self: &Rc<Self>) {
        let ui = Rc::downgrade(self);
        self.room_timer.start(TimerMode::Repeated, ROOM, move || {
            if let Some(ui) = ui.upgrade() {
                if ui.adding.borrow().is_none() && ui.asking.borrow().is_none() {
                    ui.room_timer.stop();
                }
                ui.look_for_room();
            }
        });
    }

    /// Shows how much room a folder has, if that's still where a file goes. On the
    /// disk where it is already, it has its room.
    pub fn show_room(&self, folder: &Path, free: Option<u64>, same_disk: bool) {
        if let Some(adding) = &*self.adding.borrow()
            && self.place_of(adding).1 == folder
        {
            show_room(&adding.main, free, adding.size.get());
        }
        if let Some(asking) = &*self.asking.borrow()
            && *asking.folder.borrow() == folder
        {
            let size = asking.size.filter(|_| !same_disk);
            show_room(&asking.main, free, size);
        }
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
            tr("Asking the server…")
        } else if link.is_empty() {
            tr("Its name and size will show here.")
        } else {
            tr("Only http and https links work.")
        };
        adding.show_note(&note, false);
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
        {
            let adding = self.adding.borrow();
            let Some(adding) = adding.as_ref().filter(|now| *now.asked.borrow() == link) else {
                return;
            };
            match answer {
                Ok(preview) => {
                    adding.size.set(preview.size);
                    adding.main.set_size(size_text(preview.size).into());
                    adding.main.set_name(preview.file_name.into());
                }
                Err(problem) => adding.show_note(&sentence(&problem), true),
            }
        }
        self.show_place();
    }

    fn download(&self, when: When) {
        let Some((new, start)) = self.adding.borrow().as_ref().map(|adding| {
            let (category, folder) = self.place_of(adding);
            let link = adding.main.get_link();
            let mut new = NewDownload::new(link.trim(), folder);
            new.category = category;
            // The name can still turn out to be another one.
            if adding.category.get().is_none() {
                new.category = None;
                new.sort = Sort::Category;
                if adding.folder.borrow().is_none() {
                    new.folder = self.folder();
                    new.sort = Sort::Folder;
                }
            }
            (new, adding.main.get_stop_asking())
        }) else {
            return;
        };
        self.close_adding();
        self.add(new, when);
        if self.settings.borrow().start_without_asking != start {
            self.change_settings(|settings| settings.start_without_asking = start);
        }
    }

    /// Asks about a download, after the questions before it.
    pub fn ask(self: &Rc<Self>, question: Question) {
        if let Some(asking) = &*self.asking.borrow()
            && asking.id == question.id
        {
            focus(&asking.main);
            return;
        }
        let known = |other: &Question| other.id == question.id;
        if self.questions.borrow().iter().any(known) {
            return;
        }
        self.questions.borrow_mut().push_back(question);
        self.ask_next();
    }

    fn ask_next(self: &Rc<Self>) {
        while self.asking.borrow().is_none() {
            let Some(question) = self.questions.borrow_mut().pop_front() else {
                return;
            };
            // The user may just have said not to ask again.
            if !question.begun || !self.settings.borrow().start_without_asking {
                match self.open_question(&question) {
                    Ok(()) => return,
                    Err(error) => tracing::error!("a question can't be shown: {error}"),
                }
            }
            let Question { id, category, .. } = question;
            self.send(Command::Accept(id, question.folder, category));
            self.show_started(id);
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
        main.set_no_room(!question.begun);
        main.set_stop_asking(self.settings.borrow().start_without_asking);
        main.window().on_close_requested(self.action(|ui| {
            ui.refuse();
            CloseRequestResponse::HideWindow
        }));
        main.on_download(self.action(|ui| ui.accept()));
        main.on_set_category(self.action_with(|ui, index| {
            let category = ui.category_at(index);
            if let Some(asking) = &*ui.asking.borrow() {
                asking.category.set(category);
                if !asking.folder_chosen.get() {
                    asking.folder.replace(ui.folder_of(category));
                }
                asking.show_place(&ui.lists.borrow());
            }
            ui.look_for_room();
        }));
        main.on_pick_folder(self.action(|ui| {
            if let Some(asking) = &*ui.asking.borrow() {
                let (id, start) = (asking.id, asking.folder.borrow().clone());
                ui.pick_folder(&asking.main, &start, move |ui, folder| {
                    let asking = ui.asking.borrow();
                    if let Some(asking) = asking.as_ref().filter(|now| now.id == id) {
                        asking.folder.replace(folder);
                        asking.folder_chosen.set(true);
                        asking.show_place(&ui.lists.borrow());
                    }
                    ui.look_for_room();
                });
            }
        }));
        let asking = Asking {
            main,
            id: question.id,
            folder: RefCell::new(question.folder.clone()),
            category: Cell::new(question.category),
            folder_chosen: Cell::new(false),
            size: question.size,
            home: question.begun.then(|| question.folder.clone()),
            new: question.new,
        };
        asking.show_place(&self.lists.borrow());
        let main = asking.main.clone_strong();
        self.asking.replace(Some(asking));
        self.look_for_room();
        self.watch_room();
        let id = question.id;
        self.show_in_middle(
            &main,
            (main.get_wanted_width(), main.get_wanted_height()),
            move |ui| ui.asking.borrow().as_ref().is_some_and(|now| now.id == id),
            AddWindow::invoke_take_focus,
        );
        Ok(())
    }

    /// Shows a window in the middle of the screen, if `wanted` still says so. It
    /// has no owner, because it must stay when the main window closes.
    fn show_in_middle<W: ComponentHandle + 'static>(
        self: &Rc<Self>,
        window: &W,
        (width, height): (f32, f32),
        wanted: impl Fn(&Self) -> bool + 'static,
        take_focus: fn(&W),
    ) {
        let ui = Rc::downgrade(self);
        let window = window.clone_strong();
        let showing = slint::spawn_local(async move {
            // The first window of all takes the system a moment to make.
            let made = window.window().winit_window().await;
            if !ui.upgrade().is_some_and(|ui| wanted(&ui)) {
                return;
            }
            let screen = made
                .ok()
                .and_then(|made| made.current_monitor().or(made.primary_monitor()));
            if let Some(screen) = screen {
                let (start, size) = (screen.position(), screen.size());
                #[allow(clippy::cast_possible_truncation)]
                let pixels = |length: f32| (f64::from(length) * screen.scale_factor()) as i32;
                let x = size.width.cast_signed() - pixels(width);
                let y = size.height.cast_signed() - pixels(height);
                let place = PhysicalPosition::new(start.x + x / 2, start.y + y / 2);
                window.window().set_position(place);
            }
            if let Err(error) = window.show() {
                tracing::error!("a window can't be shown: {error}");
            }
            take_focus(&window);
            focus(&window);
        });
        if let Err(error) = showing {
            tracing::error!("a window can't be shown: {error}");
        }
    }

    /// Keeps the download that was asked about.
    fn accept(self: &Rc<Self>) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        let (folder, category) = (asking.folder.take(), asking.category.get());
        self.send(Command::Accept(asking.id, folder, category));
        let start = asking.main.get_stop_asking();
        if self.settings.borrow().start_without_asking != start {
            self.change_settings(|settings| settings.start_without_asking = start);
        }
        // Before the question goes, or the system puts another program in front.
        self.show_started(asking.id);
        discard(asking.main);
        self.ask_next();
    }

    /// Brings the main window to the front with a download that the browser gave.
    /// The window is mostly closed, so a click there would seem to do nothing.
    pub fn show_started(self: &Rc<Self>, id: Id) {
        self.open_from_menu();
        self.choose_new(i32::try_from(id).unwrap_or(i32::MAX));
        // A question stays in front, because it waits for an answer.
        if let Some(asking) = &*self.asking.borrow() {
            focus(&asking.main);
        }
    }

    /// Throws away the download that was asked about, unless it was in the list
    /// before.
    fn refuse(self: &Rc<Self>) {
        if let Some(asking) = self.asking.take() {
            if asking.new {
                self.send(Command::DeleteFile(asking.id));
            }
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
            self.show_notice(&format!("The settings can't be opened: {error}."));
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
                if let Some(open) = &*ui.settings_window.borrow() {
                    ui.pick_folder(&open.main, &ui.folder(), |ui, folder| {
                        ui.change_settings(|settings| settings.folder = Some(folder));
                    });
                }
            }));
            main.on_set_start_without_asking(self.action_with(|ui, on| {
                ui.change_settings(|settings| settings.start_without_asking = on);
            }));
            main.on_set_autostart(self.action_with(|ui, on| ui.set_autostart(on)));
            main.set_can_watch(oxihaul_platform::can_watch());
            main.set_hotkey_name(oxihaul_platform::HOTKEY.into());
            main.on_set_count_links(self.action_with(|ui, on| {
                ui.set_watch(
                    |settings| settings.count_links = on,
                    |settings| {
                        settings.count_links = false;
                    },
                );
            }));
            main.on_set_hotkey(self.action_with(|ui, on| {
                ui.set_watch(
                    |settings| settings.hotkey = on,
                    |settings| {
                        settings.hotkey = false;
                    },
                );
            }));
            main.on_set_appearance(self.action_with(|ui, chosen| {
                ui.change_settings(|settings| {
                    settings.appearance = match chosen {
                        Appearance::System => oxihaul_engine::Appearance::System,
                        Appearance::Light => oxihaul_engine::Appearance::Light,
                        Appearance::Dark => oxihaul_engine::Appearance::Dark,
                    };
                });
            }));
            self.connect_settings(&main);
            let names = words::LANGUAGES.map(|(_, name)| SharedString::from(name));
            main.set_languages(ModelRc::from(names));
            main.set_version(env!("CARGO_PKG_VERSION").into());
            main.set_can_update(oxihaul_platform::updater().is_some());
            main.set_has_licences(licences().is_some());
            self.settings_window.replace(Some(SettingsOpen {
                main,
                category: RefCell::default(),
                site: RefCell::default(),
            }));
            self.show_settings();
            self.show_autostart();
            self.show_limits();
            self.show_left_types();
            self.choose_category(0);
            self.choose_site(0);
            self.show_known_news();
            self.send(Command::ShowHelpers);
            if let Some(SettingsOpen { main, .. }) = &*self.settings_window.borrow() {
                let (width, height) = (main.get_wanted_width(), main.get_wanted_height());
                if self.window.borrow().is_some() {
                    self.show_over_main(main, width, height);
                } else {
                    // As when the browser asks for them.
                    let wanted = |ui: &Self| ui.settings_window.borrow().is_some();
                    self.show_in_middle(main, (width, height), wanted, |_| {});
                }
            }
        }
        if let Some(open) = &*self.settings_window.borrow() {
            focus(&open.main);
        }
        Ok(())
    }

    /// Changes one of the settings that depend on the system, and takes it back if
    /// that doesn't work.
    fn set_watch(&self, change: impl FnOnce(&mut Settings), undo: impl FnOnce(&mut Settings)) {
        self.show_problem("");
        self.change_settings(change);
        if let Err(error) = self.watch() {
            self.change_settings(undo);
            let error = error.to_string();
            let mut letters = error.chars();
            let first = letters.next().map(|first| first.to_uppercase().to_string());
            let first = first.unwrap_or_default();
            self.show_problem(&format!("{first}{}.", letters.as_str()));
        }
    }

    fn connect_settings(self: &Rc<Self>, main: &SettingsWindow) {
        main.on_set_language(self.action_with(|ui, index| ui.set_language(index)));
        main.on_set_at_once(self.action_with(|ui, count: i32| {
            ui.change_settings(|settings| settings.at_once = count.cast_unsigned());
        }));
        main.on_set_connections(self.action_with(|ui, count: i32| {
            ui.change_settings(|settings| settings.connections = Some(count.cast_unsigned()));
        }));
        main.on_set_limit(self.action_with(|ui, index| ui.set_limit(index)));

        main.on_choose_category(self.action_with(|ui, index| ui.choose_category(index)));
        main.on_add_category(self.action(|ui| ui.choose_category(-1)));
        main.on_save_category(self.action(|ui| ui.save_category()));
        main.on_remove_category(self.action(|ui| {
            if let Some(open) = &*ui.settings_window.borrow() {
                ui.send(Command::RemoveCategory(open.category.borrow().id));
            }
        }));
        main.on_pick_category_folder(self.action(|ui| {
            if let Some(open) = &*ui.settings_window.borrow() {
                let id = open.category.borrow().id;
                let start = ui.folder_of(Some(id));
                ui.pick_folder(&open.main, &start, move |ui, folder| {
                    let open = ui.settings_window.borrow();
                    let same = |open: &&SettingsOpen| open.category.borrow().id == id;
                    if let Some(open) = open.as_ref().filter(same) {
                        open.set_category_folder(Some(folder));
                        open.main.set_category_changed(true);
                    }
                });
            }
        }));
        main.on_clear_category_folder(self.action(|ui| {
            if let Some(open) = &*ui.settings_window.borrow() {
                open.set_category_folder(None);
                open.main.set_category_changed(true);
            }
        }));

        main.on_save_left_types(self.action(|ui| {
            let typed = ui
                .settings_window
                .borrow()
                .as_ref()
                .map(|open| open.main.get_left_types());
            if let Some(typed) = typed {
                ui.change_settings(|settings| settings.left_types = tidy_types(&typed));
                ui.show_left_types();
            }
        }));
        main.on_choose_site(self.action_with(|ui, index| ui.choose_site(index)));
        main.on_add_site(self.action(|ui| ui.choose_site(-1)));
        main.on_save_site(self.action(|ui| ui.save_site()));
        main.on_remove_site(self.action(|ui| {
            if let Some(open) = &*ui.settings_window.borrow()
                && let Some(site) = open.site.borrow().clone()
            {
                ui.send(Command::RemoveSite(site));
            }
        }));

        main.on_get_program(self.action_with(|ui, index: i32| {
            let helper = usize::try_from(index).ok();
            if let Some(helper) = helper.and_then(|index| Helper::ALL.get(index)) {
                ui.show_problem("");
                ui.send(Command::GetHelper(*helper));
            }
        }));

        main.on_check_programs(self.action(|ui| {
            ui.show_problem("");
            ui.send(Command::CheckHelpers);
        }));

        main.on_get_needed(self.action(|ui| {
            ui.show_problem("");
            ui.send(Command::GetNeededHelpers);
        }));

        main.on_check_update(self.action(|ui| {
            ui.show_news(News::Checking);
            ui.send(Command::CheckUpdate);
        }));
        main.on_install_update(self.action(|ui| {
            let news = ui.news.borrow().clone();
            if let Some(News::Available(version)) = news {
                ui.show_news(News::Loading(version, 0.0));
                ui.send(Command::InstallUpdate(version));
            }
        }));
        main.on_open_news(self.action(|ui| ui.send(Command::OpenPage(update::NEWS))));
        main.on_open_extension(
            self.action(|ui| ui.send(Command::OpenPage(browser::EXTENSION_PAGE))),
        );
        main.on_open_licences(self.action(|ui| {
            if let Some(file) = licences() {
                ui.send(Command::OpenOwn(file));
            }
        }));
    }

    fn close_settings(&self) {
        if let Some(open) = self.settings_window.take() {
            discard(open.main);
        }
    }

    fn set_language(&self, index: i32) {
        let index = usize::try_from(index).unwrap_or(0);
        let Some((code, _)) = words::LANGUAGES.get(index) else {
            return;
        };
        words::choose(Some(code));
        apply_language();
        self.change_settings(|settings| settings.language = Some((*code).into()));
        // What was put together here doesn't follow by itself.
        self.show_limits();
        self.show_filters();
        self.show_place();
        self.show_grabber_texts();
        if let Some(asking) = &*self.asking.borrow() {
            asking.show_place(&self.lists.borrow());
        }
        self.show_category_names();
        // Except for what the user is typing there.
        if let Some(open) = &*self.settings_window.borrow()
            && !open.main.get_category_changed()
        {
            open.show_category();
        }
    }

    /// Shows changed categories and rules.
    pub fn show_lists(&self, lists: Lists) {
        self.lists.replace(lists);
        if let Filter::Category(id) = self.filter.get()
            && !self
                .lists
                .borrow()
                .categories
                .iter()
                .any(|one| one.id == id)
        {
            self.filter.set(Filter::All);
        }
        self.show_filters();
        self.show_filtered();
        self.show_place();
    }

    /// Shows a category in the settings. An index outside the list stands for a
    /// new one.
    pub fn choose_category(&self, index: i32) {
        if let Some(open) = &*self.settings_window.borrow() {
            let lists = self.lists.borrow();
            let known = usize::try_from(index)
                .ok()
                .and_then(|index| lists.categories.get(index));
            open.category.replace(known.cloned().unwrap_or_default());
            open.main.set_problem(SharedString::new());
            open.show_category();
        }
        self.show_category_names();
    }

    pub fn choose_category_with(&self, id: Id) {
        let place = self
            .lists
            .borrow()
            .categories
            .iter()
            .position(|one| one.id == id);
        self.choose_category(index_of(place));
    }

    fn show_category_names(&self) {
        if let Some(open) = &*self.settings_window.borrow() {
            let now = open.category.borrow().id;
            let lists = self.lists.borrow();
            let names = lists.categories.iter();
            let names = names.map(|one| choice(tr(&one.name), one.id == now));
            open.main.set_categories(model(names.collect()));
        }
    }

    fn save_category(&self) {
        if let Some(open) = &*self.settings_window.borrow() {
            let mut category = open.category.borrow().clone();
            let name = open.main.get_category_name();
            // An untouched name stays in English, so it follows the language.
            if name != tr(&category.name) {
                category.name = name.into();
            }
            category.extensions = open.main.get_category_types().into();
            open.main.set_problem(SharedString::new());
            self.send(Command::SaveCategory(category));
        }
    }

    fn show_left_types(&self) {
        if let Some(open) = &*self.settings_window.borrow() {
            let types = self.settings.borrow().left_types.clone();
            open.main.set_left_types(types.into());
            open.main.set_left_types_changed(false);
        }
    }

    /// Shows a rule in the settings. An index outside the list stands for a new
    /// one.
    pub fn choose_site(&self, index: i32) {
        if let Some(SettingsOpen { main, site, .. }) = &*self.settings_window.borrow() {
            let lists = self.lists.borrow();
            let known = usize::try_from(index)
                .ok()
                .and_then(|index| lists.sites.get(index));
            site.replace(known.map(|rule| rule.site.clone()));
            let rule = known.cloned().unwrap_or_default();
            main.set_new_site(known.is_none());
            main.set_site(rule.site.as_str().into());
            main.set_site_connections(rule.connections.unwrap_or(0).cast_signed());
            main.set_site_left(rule.never_catch);
            main.set_site_changed(false);
            main.set_problem(SharedString::new());
            main.set_sites(site_names(&lists.sites, &rule.site));
        }
    }

    /// Shows a rule that was changed in the browser. What someone is typing for
    /// another site stays.
    pub fn show_changed_site(&self, changed: &str) {
        let chosen = match &*self.settings_window.borrow() {
            Some(open) => open.site.borrow().clone().unwrap_or_default(),
            None => return,
        };
        if chosen == changed {
            self.choose_site_with(changed);
        } else if let Some(open) = &*self.settings_window.borrow() {
            let names = site_names(&self.lists.borrow().sites, &chosen);
            open.main.set_sites(names);
        }
    }

    pub fn choose_site_with(&self, site: &str) {
        let place = self
            .lists
            .borrow()
            .sites
            .iter()
            .position(|one| one.site == site);
        self.choose_site(index_of(place));
    }

    fn save_site(&self) {
        if let Some(SettingsOpen { main, site, .. }) = &*self.settings_window.borrow() {
            let most = main.get_site_connections();
            let rule = SiteRule {
                site: main.get_site().into(),
                connections: (most > 0).then(|| most.cast_unsigned()),
                never_catch: main.get_site_left(),
            };
            main.set_problem(SharedString::new());
            self.send(Command::SaveSite(rule, site.borrow().clone()));
        }
    }

    /// Shows why something in the settings didn't work.
    pub fn show_problem(&self, text: &str) {
        if let Some(open) = &*self.settings_window.borrow() {
            open.main.set_problem(sentence(text).into());
        }
    }

    /// Shows which of the programs for video are there. `found` has all of them,
    /// in their usual order. `needed` is how many megabytes are missing before any
    /// video can be downloaded.
    pub fn show_helpers(
        &self,
        found: &[(Helper, Option<Found>)],
        needed: u32,
        fetch: &Fetch,
        updates: &Updates,
    ) {
        let open = self.settings_window.borrow();
        let Some(SettingsOpen { main, .. }) = &*open else {
            return;
        };
        let newer = match updates {
            Updates::Known(newer) => newer.as_slice(),
            _ => &[],
        };
        let programs: Vec<Program> = found
            .iter()
            .map(|(helper, found)| Program {
                here: found.is_some(),
                own: found.as_ref().is_some_and(|found| found.version.is_some()),
                version: found
                    .as_ref()
                    .and_then(|found| found.version.as_deref())
                    .unwrap_or_default()
                    .trim_start_matches('v')
                    .into(),
                available: helper.file().is_some(),
                newer: newer.contains(helper),
            })
            .collect();
        main.set_programs(ModelRc::from(programs.as_slice()));
        main.set_needed(i32::try_from(needed).unwrap_or(0));
        main.set_getting(match fetch {
            Fetch::Running { received, size } => {
                i32::try_from(percent(*received, *size)).unwrap_or(0)
            }
            _ => -1,
        });
        main.set_programs_news(match updates {
            Updates::Unknown | Updates::Failed(_) => Update::Unknown,
            Updates::Checking => Update::Checking,
            Updates::Known(newer) if newer.is_empty() => Update::Newest,
            Updates::Known(_) => Update::Available,
        });
        if let (Fetch::Failed(message), _) | (_, Updates::Failed(message)) = (fetch, updates)
            && main.get_tab() == VIDEO_TAB
        {
            main.set_problem(sentence(message).into());
        }
    }

    pub fn show_news(&self, news: News) {
        if let News::Failed(message) = &news {
            tracing::warn!("no update: {message}");
            self.show_problem(message);
        } else {
            self.show_problem("");
        }
        self.news.replace(Some(news));
        self.show_known_news();
    }

    fn show_known_news(&self) {
        let open = self.settings_window.borrow();
        let news = self.news.borrow();
        let (Some(SettingsOpen { main, .. }), Some(news)) = (&*open, &*news) else {
            return;
        };
        if let News::Available(version) | News::Loading(version, _) = news {
            main.set_newer(version.to_string().into());
        }
        if let News::Loading(_, loaded) = news {
            main.set_loaded(*loaded);
        }
        main.set_update(match news {
            News::Checking => Update::Checking,
            News::Newest => Update::Newest,
            News::NoneYet => Update::NoneYet,
            News::Available(_) => Update::Available,
            News::Loading(..) => Update::Loading,
            News::Installing => Update::Installing,
            News::Failed(_) => Update::Failed,
        });
    }

    /// Opens one of the main window's menus. The place is in that window, with
    /// both edges of the button for a menu that hangs from one.
    fn open_menu(self: &Rc<Self>, page: Page, x: f32, above: f32, below: f32) {
        let is_open = |menu: &Menu| menu.own.is_some() && menu.page == page;
        let was_open = self.menu.borrow().as_ref().is_some_and(is_open);
        self.close_menu();
        // The button also closes its menu.
        let left = self.menu_left.take();
        let just_left = left.is_some_and(|left| left.elapsed() < SAME_CLICK);
        if page == Page::Main && (was_open || just_left) {
            return;
        }
        let window = self.window.borrow();
        let Some(Window { main, chosen, .. }) = &*window else {
            return;
        };
        // Some systems don't let a program place its windows.
        let corner = main.window().with_winit_window(|window| {
            window.outer_position().ok()?;
            window.inner_position().ok()
        });
        let right = page == Page::Main;
        let (own, spot) = if let Some(corner) = corner.flatten() {
            let scale = main.window().scale_factor();
            #[allow(clippy::cast_possible_truncation)]
            let pixels = |length: f32| (length * scale) as i32;
            let spot = Spot {
                x: corner.x + pixels(x),
                below: corner.y + pixels(below),
                above: corner.y + pixels(above),
                right,
            };
            match self.create_menu() {
                Ok(own) => (Some(own), spot),
                Err(error) => {
                    tracing::error!("the menu can't be opened: {error}");
                    return;
                }
            }
        } else {
            let spot = Spot {
                x: 0,
                below: 0,
                above: 0,
                right,
            };
            (None, spot)
        };
        let shown = own.as_ref().map(MenuWindow::clone_strong);
        self.menu.replace(Some(Menu {
            own,
            page,
            items: Vec::new(),
            id: chosen.get(),
            spot,
            place: (0, 0),
            opened: Instant::now(),
            beside: None,
        }));
        self.show_page(page);
        if let Some(shown) = shown {
            self.show_owned(&shown, true);
        } else {
            let x = if right { x - MENU_WIDTH } else { x };
            main.invoke_show_menu(x, below);
        }
    }

    fn create_menu(self: &Rc<Self>) -> Result<MenuWindow, PlatformError> {
        let own = MenuWindow::new()?;
        own.set_appearance(self.appearance());
        own.set_clear(oxihaul_platform::clear_windows());
        own.on_selected(self.action_with(|ui, index| ui.select(index)));
        own.on_opened(self.action_with(|ui, index| ui.open_beside(index, true)));
        own.on_pointed(self.action_with(|ui, index| {
            let weak = Rc::downgrade(ui);
            ui.menu_rest
                .start(TimerMode::SingleShot, MENU_REST, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.open_beside(index, false);
                    }
                });
        }));
        own.on_closed(self.action(|ui| ui.leave_menu()));
        self.watch_menu(&own);
        Ok(own)
    }

    /// Closes the menus when the user goes somewhere else.
    fn watch_menu(self: &Rc<Self>, own: &MenuWindow) {
        own.window().on_close_requested(self.action(|ui| {
            ui.close_menu();
            CloseRequestResponse::HideWindow
        }));
        let ui = Rc::downgrade(self);
        own.window().on_winit_window_event(move |_, event| {
            if matches!(event, winit::event::WindowEvent::Focused(false))
                && let Some(ui) = ui.upgrade()
            {
                let open = ui
                    .menu
                    .borrow()
                    .as_ref()
                    .map(|menu| (menu.page, menu.opened));
                let Some((page, opened)) = open else {
                    return EventResult::Propagate;
                };
                if page == Page::Main {
                    ui.menu_left.set(Some(Instant::now()));
                }
                let ui = Rc::downgrade(&ui);
                Timer::single_shot(FOCUS_MOVES, move || {
                    let Some(ui) = ui.upgrade() else {
                        return;
                    };
                    let now = ui.menu.borrow().as_ref().map(|menu| menu.opened);
                    if now != Some(opened) {
                        // Closed already, and maybe another one is open.
                    } else if ui.menu_has_focus() {
                        ui.menu_left.take();
                    } else {
                        ui.close_menu();
                    }
                });
            }
            EventResult::Propagate
        });
    }

    fn menu_has_focus(&self) -> bool {
        let menu = self.menu.borrow();
        let Some(menu) = &*menu else {
            return false;
        };
        let beside = menu.beside.as_ref().map(|beside| &beside.own);
        menu.own.iter().chain(beside).any(|own| {
            let focus = own.window().with_winit_window(|own| own.has_focus());
            focus.unwrap_or_default()
        })
    }

    fn close_menu(&self) {
        self.close_beside();
        if let Some(menu) = self.menu.take() {
            if let Some(own) = menu.own {
                discard(own);
            } else if let Some(window) = &*self.window.borrow() {
                window.main.invoke_close_menu();
            }
        }
    }

    /// Closes the menu and goes back to the main window.
    fn leave_menu(&self) {
        self.close_menu();
        if let Some(window) = &*self.window.borrow() {
            focus(&window.main);
        }
    }

    fn close_beside(&self) {
        self.menu_rest.stop();
        let mut menu = self.menu.borrow_mut();
        let beside = menu.as_mut().and_then(|menu| menu.beside.take());
        drop(menu);
        if let Some(beside) = beside {
            discard(beside.own);
        }
    }

    /// Opens the menu that a line leads to, next to it, or closes the one that is
    /// open for another line. With `enter`, the arrow keys go on in there.
    fn open_beside(self: &Rc<Self>, index: i32, enter: bool) {
        self.menu_rest.stop();
        let (line, page) = {
            let open = self.menu.borrow();
            let Some(open) = &*open else {
                return;
            };
            let Some((line, item)) = usize::try_from(index)
                .ok()
                .and_then(|line| Some((line, open.items.get(line)?)))
            else {
                return;
            };
            if let Some(beside) = open.beside.as_ref().filter(|beside| beside.line == line) {
                if enter {
                    beside.own.invoke_mark(0);
                    focus(&beside.own);
                }
                return;
            }
            let page = match item.deed {
                Deed::Turn(page) if open.own.is_some() => Some(page),
                _ => None,
            };
            (line, page)
        };
        self.close_beside();
        let Some(page) = page else {
            return;
        };
        let own = match self.create_beside() {
            Ok(own) => own,
            Err(error) => {
                tracing::error!("the menu can't be opened: {error}");
                return;
            }
        };
        let mut open = self.menu.borrow_mut();
        let Some(open) = &mut *open else {
            return;
        };
        let items = self.menu_items(page, open.id, false);
        let (entries, height) = menu_entries(&items);
        let (parents, _) = menu_entries(&open.items);
        let top = parents.get(line).map_or(0.0, |entry| entry.top);
        own.set_entries(model(entries));
        own.set_entries_height(height);
        let (scale, screen) = self.screen();
        #[allow(clippy::cast_possible_truncation)]
        let pixels = |length: f32| (length * scale).round() as i32;
        let (x, y) = open.place;
        let from = (
            x + pixels(MENU_OVERLAP),
            x + pixels(MENU_WIDTH - MENU_OVERLAP),
            y + pixels(top),
        );
        let size = (pixels(MENU_WIDTH), pixels(height + MENU_EDGE));
        self.put_menu(&own, menu::place_beside(from, size, screen));
        if enter {
            own.invoke_mark(0);
        }
        if let Some(first) = &open.own {
            first.invoke_mark(index);
        }
        open.beside = Some(Beside {
            own: own.clone_strong(),
            items,
            line,
        });
        // It belongs to the first menu, which would cover it with the focus.
        let first = open.own.as_ref();
        show_above(first.map(ComponentHandle::as_weak), &own, enter);
        if !enter && let Some(first) = first {
            // The arrow keys stay where they were.
            focus(first);
        }
    }

    fn create_beside(self: &Rc<Self>) -> Result<MenuWindow, PlatformError> {
        let own = MenuWindow::new()?;
        own.set_appearance(self.appearance());
        own.set_clear(oxihaul_platform::clear_windows());
        own.set_beside(true);
        own.on_selected(self.action_with(|ui, index: i32| {
            let picked = ui.menu.borrow().as_ref().and_then(|menu| {
                let items = &menu.beside.as_ref()?.items;
                Some((items.get(usize::try_from(index).ok()?)?.deed, menu.id))
            });
            if let Some((deed, id)) = picked {
                ui.act(deed, id);
            }
        }));
        own.on_pointed(self.action_with(|ui, _| {
            // The pointer has arrived, also if it touched other lines on its way.
            ui.menu_rest.stop();
            if let Some(menu) = &*ui.menu.borrow()
                && let (Some(own), Some(beside)) = (&menu.own, &menu.beside)
            {
                own.invoke_mark(i32::try_from(beside.line).unwrap_or(-1));
            }
        }));
        // Escape closes one menu at a time.
        let back = |ui: &Rc<Self>| {
            if let Some(Menu { own: Some(own), .. }) = &*ui.menu.borrow() {
                focus(own);
            }
            ui.close_beside();
        };
        own.on_left(self.action(back));
        own.on_closed(self.action(back));
        self.watch_menu(&own);
        Ok(own)
    }

    /// Moves a menu's window. Its shadow lies around that place.
    fn put_menu(&self, own: &MenuWindow, (x, y): (i32, i32)) {
        #[allow(clippy::cast_possible_truncation)]
        let edge = if own.get_clear() {
            (MENU_SHADOW * self.screen().0).round() as i32
        } else {
            0
        };
        let place = PhysicalPosition::new(x - edge, y - edge);
        own.window().set_position(place);
    }

    /// The scale of the main window, and the edges of the screen it is on.
    fn screen(&self) -> (f32, (i32, i32, i32, i32)) {
        let everywhere = (i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2);
        let window = self.window.borrow();
        let Some(main) = window.as_ref().map(|window| window.main.window()) else {
            return (1.0, everywhere);
        };
        let screen = main.with_winit_window(|window| {
            let screen = window.current_monitor()?;
            let (start, size) = (screen.position(), screen.size());
            Some((
                start.x,
                start.y,
                start.x + size.width.cast_signed(),
                start.y + size.height.cast_signed(),
            ))
        });
        (main.scale_factor(), screen.flatten().unwrap_or(everywhere))
    }

    /// What a menu holds for the download with this number. `replaces` says whether
    /// it takes the place of the one it opens from.
    fn menu_items(&self, page: Page, id: i32, replaces: bool) -> Vec<Item> {
        let texts = |choices: Vec<Choice>| {
            let texts = choices.into_iter();
            texts.map(|one| (one.title.into(), one.chosen))
        };
        let window = self.window.borrow();
        let rows = window.iter().flat_map(|window| window.rows.iter());
        let row = rows
            .into_iter()
            .find(|row| row.id == id)
            .unwrap_or_default();
        match page {
            Page::Main => menu::main(),
            Page::Download => menu::download(&row),
            Page::Show => menu::choices(page, replaces, texts(self.filter_choices()), Deed::Filter),
            Page::Limits => {
                let limits = limit_choices(self.settings.borrow().speed_limit);
                menu::choices(page, replaces, texts(limits), Deed::Limit)
            }
            Page::Categories => {
                let now = Some(Id::from(row.category)).filter(|id| *id != 0);
                let categories = category_choices(&self.lists.borrow(), now);
                menu::choices(page, replaces, texts(categories), Deed::Category)
            }
        }
    }

    /// Fills the open menu.
    fn show_page(&self, page: Page) {
        let mut open = self.menu.borrow_mut();
        let Some(open) = &mut *open else {
            return;
        };
        open.items = self.menu_items(page, open.id, true);
        open.page = page;
        let (entries, height) = menu_entries(&open.items);
        let Some(own) = &open.own else {
            if let Some(window) = &*self.window.borrow() {
                window.main.set_entries(model(entries));
                window.main.set_entries_height(height);
                window.main.set_inner_menu(page.parent().is_some());
            }
            return;
        };
        own.set_entries(model(entries));
        own.set_entries_height(height);
        let (scale, screen) = self.screen();
        #[allow(clippy::cast_possible_truncation)]
        let pixels = |length: f32| (length * scale).round() as i32;
        let size = (pixels(MENU_WIDTH), pixels(height + MENU_EDGE));
        open.place = menu::place(open.spot, size, screen);
        self.put_menu(own, open.place);
    }

    /// Does what an item of the open menu is for.
    fn select(self: &Rc<Self>, index: i32) {
        let picked = self.menu.borrow().as_ref().and_then(|menu| {
            let item = menu.items.get(usize::try_from(index).ok()?)?;
            Some((item.deed, menu.id))
        });
        let Some((deed, id)) = picked else {
            return;
        };
        if let Deed::Turn(page) = deed {
            let own = matches!(&*self.menu.borrow(), Some(Menu { own: Some(_), .. }));
            if own {
                self.open_beside(index, false);
            } else {
                self.show_page(page);
            }
            return;
        }
        self.act(deed, id);
    }

    /// Does what an item of a menu is for, and closes the menus.
    fn act(self: &Rc<Self>, deed: Deed, id: i32) {
        self.leave_menu();
        let download = Id::from(id);
        // The questions are about the chosen one.
        let ask = |ask: fn(&MainWindow)| {
            self.choose(id);
            if let Some(window) = &*self.window.borrow()
                && window.chosen.get() == window.main.get_current().id
            {
                ask(&window.main);
            }
        };
        match deed {
            Deed::Turn(_) => {}
            Deed::PauseAll => self.send(Command::PauseAll),
            Deed::ResumeAll => self.send(Command::ResumeAll),
            Deed::Filter(index) => self.set_filter(index),
            Deed::Limit(index) => self.set_limit(index),
            Deed::Category(index) => {
                self.send(Command::SetCategory(download, self.category_at(index)));
            }
            Deed::Grabber => self.open_grabber(grab::Paste::Offer),
            Deed::Settings => self.open_settings(),
            Deed::Quit => self.end(Command::Quit),
            Deed::Pause => self.send(Command::Pause(download)),
            Deed::Resume => self.send(Command::Resume(download)),
            Deed::QueueFirst => self.send(Command::QueueFirst(download)),
            Deed::OpenFile => self.send(Command::OpenFile(download)),
            Deed::OpenFolder => self.send(Command::OpenFolder(download)),
            Deed::CopyLink => self.send(Command::CopyLink(download)),
            Deed::ReplaceLink => ask(MainWindow::invoke_ask_link),
            Deed::Restart => ask(|main| main.set_bar(Bar::Restart)),
            Deed::Remove => ask(MainWindow::invoke_ask_remove),
            Deed::DeleteFile => ask(|main| main.set_bar(Bar::DeleteFile)),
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
        drop(window);
        self.show_owned(small, true);
    }

    /// Shows a window that belongs to the main one.
    fn show_owned(&self, small: &(impl ComponentHandle + 'static), take_focus: bool) {
        let window = self.window.borrow();
        let owner = window.as_ref().map(|window| window.main.as_weak());
        show_above(owner, small, take_focus);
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
        self.show_grabber_appearance();
        if let Some(SettingsOpen { main, .. }) = &*self.settings_window.borrow() {
            let settings = self.settings.borrow();
            main.set_count_links(settings.count_links);
            main.set_hotkey(settings.hotkey);
            main.set_appearance(appearance);
            main.set_folder(view::short_path(&self.folder(), PATH_LENGTH).into());
            main.set_language(index_of(Some(words::chosen())));
            main.set_start_without_asking(settings.start_without_asking);
            main.set_at_once(settings.at_once.cast_signed());
            let connections = settings.connections.unwrap_or(DEFAULT_CONNECTIONS);
            main.set_connections(connections.cast_signed());
        }
    }

    fn set_autostart(&self, on: bool) {
        if let Err(error) = oxihaul_platform::set_autostart(on) {
            self.show_notice(&format!("Starting at login can't be changed: {error}."));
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
        if let Some(SettingsOpen { main, .. }) = &*self.settings_window.borrow() {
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
            window.main.set_notice(sentence(text).into());
        }
    }

    pub fn copy(&self, text: &str) {
        if let Some(window) = &*self.window.borrow() {
            self.own_copy.replace(text.into());
            window.main.invoke_copy(text.into());
        }
    }

    pub fn show_rows(&self, rows: Vec<Row>, speed: &str) {
        if let Some(window) = &*self.window.borrow() {
            window.all.replace(rows);
            window.main.set_total_speed(speed.into());
            window.main.set_loaded(true);
        }
        self.show_filtered();
    }

    /// Chooses a download that was just added, and makes sure that it shows.
    pub fn choose_new(&self, id: i32) {
        self.set_filter(0);
        self.choose(id);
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

impl SettingsOpen {
    fn show_category(&self) {
        let category = self.category.borrow().clone();
        self.main.set_new_category(category.id == 0);
        self.main.set_category_name(tr(&category.name).into());
        self.main.set_category_types(category.extensions.into());
        self.set_category_folder(category.folder);
        self.main.set_category_changed(false);
    }

    fn set_category_folder(&self, folder: Option<PathBuf>) {
        let short = folder
            .as_deref()
            .map(|folder| view::short_path(folder, SHORT_PATH_LENGTH));
        self.main.set_category_has_folder(short.is_some());
        self.main
            .set_category_folder(short.unwrap_or_default().into());
        self.category.borrow_mut().folder = folder;
    }
}

impl Adding {
    /// Shows something in place of a file's name and size.
    fn show_note(&self, note: &str, failed: bool) {
        self.size.set(None);
        self.main.set_no_room(false);
        self.main.set_name(SharedString::new());
        self.main.set_note(note.into());
        self.main.set_failed(failed);
    }
}

impl Asking {
    fn show_place(&self, lists: &Lists) {
        show_place(
            &self.main,
            lists,
            self.category.get(),
            &self.folder.borrow(),
        );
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

/// Shows where a new download goes.
fn show_place(main: &AddWindow, lists: &Lists, category: Option<Id>, folder: &Path) {
    let choices = category_choices(lists, category);
    if let Some(chosen) = choices.iter().find(|one| one.chosen) {
        main.set_category(chosen.title.clone());
    }
    main.set_categories(model(choices));
    main.set_folder(view::short_path(folder, PATH_LENGTH).into());
}

/// Shows how much room there is, and whether that's too little.
fn show_room(main: &AddWindow, free: Option<u64>, size: Option<u64>) {
    let missing = size.zip(free).filter(|(size, free)| size > free);
    let text = match (missing, free) {
        (Some((size, free)), _) => fill(
            "Only {} free, and this file needs {}.",
            &[&view::bytes(free), &view::bytes(size)],
        ),
        (None, Some(free)) => fill("{} free", &[&view::bytes(free)]),
        (None, None) => String::new(),
    };
    main.set_room(text.into());
    main.set_no_room(missing.is_some());
}

/// None, and then each category.
fn category_choices(lists: &Lists, now: Option<Id>) -> Vec<Choice> {
    let categories = lists.categories.iter();
    let categories = categories.map(|one| choice(tr(&one.name), now == Some(one.id)));
    let mut choices = vec![choice(tr("None"), false)];
    choices.extend(categories);
    if !choices.iter().any(|one| one.chosen) {
        choices[0].chosen = true;
    }
    choices
}

fn choice(title: String, chosen: bool) -> Choice {
    Choice {
        title: title.into(),
        chosen,
    }
}

fn model<T: Clone + 'static>(list: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(list))
}

fn site_names(rules: &[SiteRule], chosen: &str) -> ModelRc<Choice> {
    let names = rules.iter();
    let names = names.map(|rule| choice(rule.site.clone(), rule.site == chosen));
    model(names.collect())
}

/// An index for Slint, where -1 stands for none.
fn index_of(place: Option<usize>) -> i32 {
    place
        .and_then(|place| i32::try_from(place).ok())
        .unwrap_or(-1)
}

fn limit_choices(now: Option<u64>) -> Vec<Choice> {
    let one = |limit: &Option<u64>| choice(limit_text(*limit), *limit == now);
    LIMITS.iter().map(one).collect()
}

/// The lines of a menu with their places, and the height of them all.
#[allow(clippy::cast_precision_loss)]
fn menu_entries(items: &[Item]) -> (Vec<Entry>, f32) {
    let mut top = 0.0;
    let entries = items.iter().map(|item| {
        if item.apart {
            top += MENU_LINE;
        }
        let entry = Entry {
            title: item.title.as_str().into(),
            chosen: item.chosen,
            opens: matches!(item.deed, Deed::Turn(_)),
            apart: item.apart,
            top,
        };
        top += MENU_STEP;
        entry
    });
    let entries = entries.collect();
    (entries, top - 1.0)
}

fn limit_text(limit: Option<u64>) -> String {
    match limit {
        None => tr("No limit"),
        Some(limit) if limit < 1 << 20 => fill("{} KB/s", &[&(limit >> 10).to_string()]),
        Some(limit) => fill("{} MB/s", &[&(limit >> 20).to_string()]),
    }
}

/// Shows the windows in the language that was chosen. Works only once there is
/// one, or a tray icon.
fn apply_language() {
    let (code, _) = words::LANGUAGES[words::chosen()];
    if let Err(error) = slint::select_bundled_translation(code) {
        tracing::debug!("the language stays: {error}");
    }
}

/// The licences next to the program, in a copy made for release.
fn licences() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    Some(program.with_file_name(LICENCES)).filter(|file| file.is_file())
}

/// Brings a window back if its place isn't on a screen any more.
fn check_place(main: &MainWindow) {
    let main = main.clone_strong();
    let checking = slint::spawn_local(async move {
        let Ok(made) = main.window().winit_window().await else {
            return;
        };
        // Not every system tells where a window is.
        let Ok(at) = made.outer_position() else {
            return;
        };
        let width = made.outer_size().width.cast_signed();
        let screens: Vec<_> = made
            .available_monitors()
            .map(|screen| (screen.position(), screen.size()))
            .collect();
        if screens.is_empty() || can_be_reached(at, width, &screens) {
            return;
        }
        let first = made.primary_monitor().map(|screen| screen.position());
        let start = first.unwrap_or(screens[0].0);
        main.window()
            .set_position(PhysicalPosition::new(start.x + 100, start.y + 100));
    });
    if let Err(error) = checking {
        tracing::warn!("the window's place wasn't checked: {error}");
    }
}

/// Whether enough of a window's title bar is on a screen to drag it.
fn can_be_reached(
    at: winit::dpi::PhysicalPosition<i32>,
    width: i32,
    screens: &[(
        winit::dpi::PhysicalPosition<i32>,
        winit::dpi::PhysicalSize<u32>,
    )],
) -> bool {
    const ENOUGH: i32 = 60;
    screens.iter().any(|(start, size)| {
        let right = start.x + size.width.cast_signed();
        let bottom = start.y + size.height.cast_signed();
        // A maximized window or a shadow can begin a little outside.
        at.x + width >= start.x + ENOUGH
            && at.x <= right - ENOUGH
            && at.y >= start.y - 10
            && at.y <= bottom - 20
    })
}

fn size_text(size: Option<u64>) -> String {
    size.map_or_else(|| tr("Size not known"), view::bytes)
}

/// Shows a window that belongs to another one and stays above it.
fn show_above<O: ComponentHandle + 'static>(
    owner: Option<slint::Weak<O>>,
    small: &(impl ComponentHandle + 'static),
    take_focus: bool,
) {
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
        if take_focus {
            focus(&small);
        }
    });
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
fn update_rows(model: &VecModel<Row>, rows: Vec<Row>) {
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

#[cfg(test)]
mod tests {
    use winit::dpi::{PhysicalPosition, PhysicalSize};

    use super::*;

    #[test]
    fn a_window_outside_every_screen_is_found() {
        let screens = [
            (PhysicalPosition::new(0, 0), PhysicalSize::new(1920, 1080)),
            (
                PhysicalPosition::new(-1280, 0),
                PhysicalSize::new(1280, 720),
            ),
        ];
        let reached = |x, y| can_be_reached(PhysicalPosition::new(x, y), 300, &screens);
        assert!(reached(100, 100) && reached(-8, -8) && reached(-1200, 600));
        // Below the smaller screen, above both, and on one that is gone.
        assert!(!reached(-1200, 900) && !reached(100, -200) && !reached(2500, 100));
        assert!(!reached(1900, 100), "too little of it shows");
    }

    #[test]
    fn limits_have_short_names() {
        let names: Vec<String> = LIMITS.into_iter().map(limit_text).collect();
        assert_eq!(names[..4], ["No limit", "256 KB/s", "512 KB/s", "1 MB/s"]);
    }
}
