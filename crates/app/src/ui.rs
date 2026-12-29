//! The tray icon and the window. Everything here runs on the main thread,
//! except [`run`], which brings other threads' work to it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use oxihaul_protocol::{Answer, Request};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize,
    PlatformError, Timer, VecModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::Command;
use crate::view;

#[allow(unreachable_pub)]
mod made {
    slint::include_modules!();
}
pub use made::{Action, Row, Tone};
use made::{Bar, LimitChoice, MainWindow, Tray};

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

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

pub struct Ui {
    commands: UnboundedSender<Command>,
    tray: Option<Tray>,
    /// Exists only while it is open.
    window: RefCell<Option<Window>>,
    /// Where the window was when it closed, and its size.
    place: Cell<Option<(PhysicalPosition, PhysicalSize)>>,
    /// Index into [`LIMITS`].
    limit: Cell<usize>,
    quitting: Cell<bool>,
}

struct Window {
    main: MainWindow,
    rows: Rc<VecModel<Row>>,
    chosen: Cell<i32>,
}

/// Creates the tray icon. Call it once, on the main thread.
pub fn start(commands: UnboundedSender<Command>) -> Result<(), PlatformError> {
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
        place: Cell::default(),
        limit: Cell::new(0),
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
            self.show_autostart();
            self.send(Command::Opened);
        }
        if let Some(window) = &*self.window.borrow() {
            let main = window.main.as_weak();
            // A new window can only take the focus once the system has shown it.
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(main) = main.upgrade() {
                    main.window().set_minimized(false);
                    main.window()
                        .with_winit_window(|window| window.focus_window());
                }
            });
        }
        Ok(())
    }

    fn create(self: &Rc<Self>) -> Result<Window, PlatformError> {
        let main = MainWindow::new()?;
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
        main.on_is_link(|text| view::is_link(&text));
        main.on_choose(self.action_with(|ui, id| ui.choose(id)));
        main.on_add(self.action_with(|ui, link: slint::SharedString| {
            ui.send(Command::Add(link.into()));
        }));
        main.on_pause(self.action_with(|ui, id: i32| ui.send(Command::Pause(id.into()))));
        main.on_resume(self.action_with(|ui, id: i32| ui.send(Command::Resume(id.into()))));
        main.on_restart(self.action_with(|ui, id: i32| ui.send(Command::Restart(id.into()))));
        main.on_remove(self.action_with(|ui, id: i32| ui.send(Command::Remove(id.into()))));
        main.on_delete_file(self.action_with(|ui, id: i32| {
            ui.send(Command::DeleteFile(id.into()));
        }));
        main.on_open_file(self.action_with(|ui, id: i32| ui.send(Command::OpenFile(id.into()))));
        main.on_open_folder(self.action_with(|ui, id: i32| {
            ui.send(Command::OpenFolder(id.into()));
        }));
        main.on_copy_link(self.action_with(|ui, id: i32| ui.send(Command::CopyLink(id.into()))));
        main.on_pause_all(self.action(|ui| ui.send(Command::PauseAll)));
        main.on_resume_all(self.action(|ui| ui.send(Command::ResumeAll)));
        main.on_set_limit(self.action_with(|ui, index| ui.set_limit(index)));
        main.on_set_autostart(self.action_with(|ui, on| ui.set_autostart(on)));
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
            if let Some(window) = &*ui.window.borrow() {
                window.main.invoke_open_add();
            }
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
        self.send(Command::Closed);
        let shown = window.main.window();
        if !shown.is_minimized() && !shown.is_maximized() {
            self.place.set(Some((shown.position(), shown.size())));
        }
        // Later, because the window itself may be asking.
        Timer::single_shot(Duration::ZERO, move || {
            let _ = window.main.hide();
            drop(window);
        });
    }

    fn quit(&self) {
        if !self.quitting.replace(true) {
            self.close();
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
        if let Some(window) = &*self.window.borrow() {
            window.main.set_autostart_supported(supported);
            window.main.set_autostart(on);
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
            window.main.set_bar(Bar::Notice);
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
            window.show_chosen();
        }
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
        if before.id != row.id
            && matches!(
                self.main.get_bar(),
                Bar::Remove | Bar::Restart | Bar::DeleteFile
            )
        {
            // The question was about another download.
            self.main.set_bar(Bar::None);
        }
        self.chosen.set(row.id);
        if before != row {
            self.main.set_current(row);
        }
    }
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
