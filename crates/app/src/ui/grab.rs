//! The window of the link grabber, and the number on the tray icon.
//!
//! The window opens because someone asks for it: in the browser, in a menu or with a
//! key. Copying a link only changes the number.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use oxihaul_grabber::{Finder, Group, Status};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, PlatformError, Rgba8Pixel,
    SharedPixelBuffer, SharedString, VecModel,
};

use super::made::{GrabWindow, Link, Tone};
use super::{Ui, choice, discard, focus, model};
use crate::backend::{Command, When};
use crate::copied;
use crate::grab::Source;
use crate::results::{Findings, Item, Results, SIZES, State};
use crate::view;
use crate::words::{fill, sentence, tr};

/// About 500 links. Writing in a longer text is slow, so it is searched at once and
/// not shown.
const LONGEST_SHOWN: usize = 30_000;
/// How much of a link fits under the list.
const LINK_LENGTH: usize = 300;

/// What to do with the text on the clipboard, or another one.
pub(super) enum Paste {
    /// Fill it in, if there are links in it.
    Offer,
    /// The same, and look for files at once.
    Start,
    Text(String),
}

/// The window, and what it shows.
pub(super) struct Grabbing {
    main: GrabWindow,
    /// The search that the results belong to.
    number: Cell<u64>,
    results: RefCell<Results>,
    links: Rc<VecModel<Link>>,
    /// The places of these links in the results.
    shown: RefCell<Vec<usize>>,
    /// The link under the pointer.
    pointed: Cell<i32>,
    /// What to say instead of the usual, and whether it's a problem.
    note: RefCell<Option<(String, bool)>>,
}

fn has_links(text: &str) -> bool {
    count_links(text) > 0
}

fn count_links(text: &str) -> usize {
    let mut finder = Finder::new();
    finder.text(text);
    finder.finish().len()
}

impl Ui {
    /// Opens the window for text with links, if that's what it is.
    pub(super) fn grab_links_in(self: &Rc<Self>, text: &str) -> bool {
        let several = !view::is_link(text) && has_links(text);
        if several {
            self.open_grabber(Paste::Text(text.into()));
        }
        several
    }

    /// Opens the window, or brings it to the front.
    pub(super) fn open_grabber(self: &Rc<Self>, paste: Paste) {
        if self.quitting.get() {
            return;
        }
        if let Err(error) = self.make_grabber() {
            tracing::error!("the link grabber can't be opened: {error}");
            self.show_notice(&format!("The window can't be opened: {error}."));
            return;
        }
        let grabbing = self.grabbing.borrow();
        let Some(Grabbing { main, results, .. }) = &*grabbing else {
            return;
        };
        let start = !matches!(paste, Paste::Offer);
        let text = match paste {
            Paste::Text(text) => text,
            // Not in place of what is there already.
            Paste::Offer if !main.get_text().is_empty() || !results.borrow().items.is_empty() => {
                String::new()
            }
            Paste::Offer | Paste::Start => main.invoke_pasted().into(),
        };
        if has_links(&text) {
            if start {
                self.send_text(main, text);
            } else if text.len() <= LONGEST_SHOWN {
                // The next line can follow right away.
                fill_editor(main, &format!("{}\n", text.trim()));
            }
        }
        focus(main);
    }

    fn make_grabber(self: &Rc<Self>) -> Result<(), PlatformError> {
        if self.grabbing.borrow().is_some() {
            return Ok(());
        }
        let main = GrabWindow::new()?;
        super::apply_language();
        main.set_appearance(self.appearance());
        let links = Rc::new(VecModel::default());
        main.set_links(ModelRc::from(links.clone()));
        main.window().on_close_requested(self.action(|ui| {
            ui.close_grabber();
            CloseRequestResponse::HideWindow
        }));
        main.on_find(self.action(|ui| ui.find_files()));
        main.on_edited(self.action(|ui| {
            let long = |open: &Grabbing| open.main.get_text().len() > LONGEST_SHOWN;
            if ui.grabbing.borrow().as_ref().is_some_and(long) {
                ui.find_files();
            } else if let Some(grabbing) = &*ui.grabbing.borrow() {
                show_count(&grabbing.main);
            }
        }));
        main.on_name_edited(self.action(|ui| {
            ui.change_results(|results, main| results.filter.name = main.get_name().into());
        }));
        main.on_choose_group(self.action_with(|ui, index| {
            ui.change_results(|results, _| {
                let group = place(index).and_then(|place| Some(results.groups().get(place)?.0));
                results.choose_group(group);
            });
        }));
        main.on_choose_kind(self.action_with(|ui, index| {
            ui.change_results(|results, _| {
                results.filter.kind =
                    place(index).and_then(|place| results.kinds().get(place).cloned());
            });
        }));
        main.on_choose_site(self.action_with(|ui, index| {
            ui.change_results(|results, _| {
                results.filter.site =
                    place(index).and_then(|place| results.sites().get(place).cloned());
            });
        }));
        main.on_choose_size(self.action_with(|ui, index| {
            ui.change_results(|results, _| {
                let least = usize::try_from(index).ok();
                let least = least.and_then(|index| SIZES.get(index));
                results.filter.least = least.copied().unwrap_or(0);
            });
        }));
        main.on_pick(self.action_with(|ui, index| ui.pick(index)));
        main.on_pick_all(self.action_with(|ui, on| {
            if let Some(grabbing) = &*ui.grabbing.borrow() {
                grabbing.results.borrow_mut().pick_shown(on);
                grabbing.show();
            }
        }));
        let ui = Rc::downgrade(self);
        main.on_point_at(move |index, over| {
            if let Some(ui) = ui.upgrade()
                && let Some(grabbing) = &*ui.grabbing.borrow()
            {
                grabbing.point_at(index, over);
            }
        });
        main.on_download(self.action(|ui| ui.download_picked(When::Now)));
        main.on_queue(self.action(|ui| ui.download_picked(When::Queued)));
        let grabbing = Grabbing {
            main: main.clone_strong(),
            number: Cell::new(0),
            results: RefCell::default(),
            links,
            shown: RefCell::default(),
            pointed: Cell::new(-1),
            note: RefCell::default(),
        };
        grabbing.show();
        self.grabbing.replace(Some(grabbing));
        let size = (main.get_wanted_width(), main.get_wanted_height());
        self.show_in_middle(
            &main,
            size,
            |ui| ui.grabbing.borrow().is_some(),
            GrabWindow::invoke_take_focus,
        );
        Ok(())
    }

    pub(super) fn close_grabber(&self) {
        if let Some(grabbing) = self.grabbing.take() {
            self.send(Command::StopGrab);
            discard(grabbing.main);
        }
    }

    /// Looks for files in what is in the field.
    fn find_files(&self) {
        if let Some(Grabbing { main, .. }) = &*self.grabbing.borrow() {
            let text = String::from(main.get_text());
            if !text.trim().is_empty() {
                self.send_text(main, text);
            }
        }
    }

    fn send_text(&self, main: &GrabWindow, text: String) {
        let shown = if text.len() > LONGEST_SHOWN {
            ""
        } else {
            text.trim()
        };
        main.set_text(shown.into());
        show_count(main);
        self.send(Command::Grab(Source::Text(text)));
    }

    /// A search began. Its results come later.
    pub fn begin_grab(self: &Rc<Self>, number: u64, open: bool) {
        if self.quitting.get() {
            return;
        }
        if open && let Err(error) = self.make_grabber() {
            tracing::error!("the link grabber can't be opened: {error}");
            return;
        }
        if let Some(grabbing) = &*self.grabbing.borrow() {
            if open {
                grabbing.main.set_text(SharedString::new());
                show_count(&grabbing.main);
                focus(&grabbing.main);
            }
            grabbing.number.set(number);
            grabbing.results.take();
            grabbing.main.set_name(SharedString::new());
            grabbing.main.set_has_results(true);
            grabbing.main.set_pasting(false);
            grabbing.say(tr("Looking for files…"), false);
            grabbing.show();
        }
    }

    pub fn show_findings(&self, number: u64, findings: Result<Findings, String>) {
        let grabbing = self.grabbing.borrow();
        let Some(grabbing) = grabbing.as_ref().filter(|now| now.number.get() == number) else {
            return;
        };
        match findings {
            Ok(findings) => {
                if findings.found.is_empty() {
                    grabbing.say(tr("There are no links here."), false);
                } else {
                    grabbing.note.take();
                }
                let mut results = Results::new(findings);
                let links = results.ask_early();
                let visit = results.visit().clone();
                grabbing.results.replace(results);
                self.send(Command::CheckLinks(number, visit, links));
                grabbing.main.invoke_to_top();
                grabbing.main.invoke_focus_list();
            }
            Err(problem) => grabbing.say(sentence(&problem), true),
        }
        grabbing.show();
    }

    pub fn show_statuses(&self, number: u64, statuses: Vec<(usize, Status)>) {
        let grabbing = self.grabbing.borrow();
        if let Some(grabbing) = grabbing.as_ref().filter(|now| now.number.get() == number) {
            let mut results = grabbing.results.borrow_mut();
            for (index, status) in statuses {
                results.tell(index, status);
            }
            drop(results);
            grabbing.show();
        }
    }

    /// Changes the filters.
    fn change_results(&self, change: impl FnOnce(&mut Results, &GrabWindow)) {
        if let Some(grabbing) = &*self.grabbing.borrow() {
            change(&mut grabbing.results.borrow_mut(), &grabbing.main);
            grabbing.main.invoke_to_top();
            grabbing.show();
        }
    }

    fn pick(&self, index: i32) {
        let grabbing = self.grabbing.borrow();
        let Some(grabbing) = &*grabbing else {
            return;
        };
        let index = usize::try_from(index).ok();
        let place = index.and_then(|index| grabbing.shown.borrow().get(index).copied());
        if let Some(place) = place {
            let mut results = grabbing.results.borrow_mut();
            let picked = !results.items[place].picked;
            results.items[place].picked = picked;
            // What looks like a page is only asked about when someone wants it.
            let url = results.items[place].found.url.clone();
            let links = results.ask(|item| picked && item.found.url == url);
            let visit = results.visit().clone();
            drop(results);
            self.send(Command::CheckLinks(grabbing.number.get(), visit, links));
            grabbing.show();
        }
    }

    fn download_picked(self: &Rc<Self>, when: When) {
        let new = match &*self.grabbing.borrow() {
            Some(grabbing) => grabbing.results.borrow().downloads(&self.folder()),
            None => return,
        };
        if new.is_empty() {
            return;
        }
        self.close_grabber();
        self.send(Command::AddMany(new, when));
        // Where they are now.
        self.open_from_menu();
    }

    /// Shows the window's own texts again, after a change of the language.
    pub(super) fn show_grabber_texts(&self) {
        if let Some(grabbing) = &*self.grabbing.borrow() {
            grabbing.show();
        }
    }

    pub(super) fn show_grabber_appearance(&self) {
        if let Some(grabbing) = &*self.grabbing.borrow() {
            grabbing.main.set_appearance(self.appearance());
        }
    }

    /// Follows the clipboard and the key, or stops that, as the settings say.
    /// Returns what doesn't work.
    pub(super) fn watch(&self) -> Result<(), oxihaul_platform::Error> {
        let (count_links, hotkey) = {
            let settings = self.settings.borrow();
            (settings.count_links, settings.hotkey)
        };
        if !count_links {
            self.clipboard_watch.take();
            self.copied.take();
            self.show_copied();
        } else if self.clipboard_watch.borrow().is_none() {
            let watch = oxihaul_platform::watch_clipboard(|text| {
                super::run(move |ui| ui.count_copied(&text));
            })?;
            self.clipboard_watch.replace(Some(watch));
        }
        if !hotkey {
            self.hotkey_watch.take();
        } else if self.hotkey_watch.borrow().is_none() {
            let watch = oxihaul_platform::watch_hotkey(|| {
                super::run(|ui| ui.open_grabber(Paste::Start));
            })?;
            self.hotkey_watch.replace(Some(watch));
        }
        Ok(())
    }

    /// Only counts. This must never open a window.
    fn count_copied(&self, text: &str) {
        // One last text can arrive after it was turned off.
        let on = self.clipboard_watch.borrow().is_some();
        if on && *self.own_copy.borrow() != text && self.copied.borrow_mut().add(text) {
            self.show_copied();
        }
    }

    fn show_copied(&self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let count = self.copied.borrow().count();
        if count > 0
            && let Some(plain) = tray.get_plain().to_rgba8()
        {
            let (width, height) = (plain.width(), plain.height());
            let mut bytes = plain.as_bytes().to_vec();
            copied::write_on(&mut bytes, width as usize, count);
            let numbered = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&bytes, width, height);
            tray.set_numbered(Image::from_rgba8(numbered));
            tracing::debug!("the tray icon shows {count} copied links");
        }
        tray.set_copied(i32::try_from(count).unwrap_or(i32::MAX));
    }

    /// Opens the window from the tray icon, with the links that were copied.
    pub(super) fn open_copied(self: &Rc<Self>) {
        let links = self.copied.borrow_mut().take();
        self.show_copied();
        self.open_grabber(if links.is_empty() {
            Paste::Offer
        } else {
            Paste::Text(links)
        });
    }
}

/// A size without decimals that say nothing.
fn round(size: u64) -> String {
    view::bytes(size).replace(".0", "").replace(",0", "")
}

/// Shows a text to search, as if someone had just written it.
fn fill_editor(main: &GrabWindow, text: &str) {
    main.invoke_fill(text.into(), i32::try_from(text.len()).unwrap_or_default());
    show_count(main);
}

/// Says how many links are in the text to search.
fn show_count(main: &GrabWindow) {
    let count = match count_links(&main.get_text()) {
        0 => String::new(),
        1 => tr("1 link"),
        count => fill("{} links", &[&count.to_string()]),
    };
    main.set_found_in_text(count.into());
}

/// The place behind the first choice, which stands for everything.
fn place(index: i32) -> Option<usize> {
    usize::try_from(index).ok()?.checked_sub(1)
}

impl Grabbing {
    fn say(&self, text: String, failed: bool) {
        self.note.replace(Some((text, failed)));
    }

    fn point_at(&self, index: i32, over: bool) {
        if !over && self.pointed.get() != index {
            return;
        }
        self.pointed.set(if over { index } else { -1 });
        let link = usize::try_from(self.pointed.get()).ok().and_then(|index| {
            let place = *self.shown.borrow().get(index)?;
            let results = self.results.borrow();
            let link = results.items.get(place)?.found.url.as_str();
            Some(link.chars().take(LINK_LENGTH).collect::<String>())
        });
        self.main.set_pointed_link(link.unwrap_or_default().into());
    }

    /// Shows the results as they are now.
    fn show(&self) {
        let results = self.results.borrow();
        let shown = results.shown();
        let sites = results.sites();
        let links = shown.iter().map(|index| link(&results.items[*index]));
        let links: Vec<Link> = links.collect();
        if self.links.row_count() == links.len() && *self.shown.borrow() == shown {
            // Only what changed is drawn again.
            for (index, link) in links.into_iter().enumerate() {
                if self.links.row_data(index).as_ref() != Some(&link) {
                    self.links.set_row_data(index, link);
                }
            }
        } else {
            self.links.set_vec(links);
            self.point_at(-1, true);
        }

        let filter = &results.filter;
        let everything = fill("All ({})", &[&results.items.len().to_string()]);
        let mut groups = vec![choice(everything, filter.group.is_none())];
        groups.extend(results.groups().into_iter().map(|(group, count)| {
            let title = format!("{} ({count})", group_name(group));
            choice(title, filter.group == Some(group))
        }));
        self.main.set_groups(model(groups));

        let mut kinds = vec![choice(tr("All types"), filter.kind.is_none())];
        kinds.extend(results.kinds().into_iter().map(|kind| {
            let chosen = filter.kind.as_ref() == Some(&kind);
            choice(kind, chosen)
        }));
        self.main.set_kinds(model(kinds));
        let kind = filter.kind.clone().unwrap_or_else(|| tr("Type"));
        self.main.set_kind(kind.into());

        let mut choices = vec![choice(tr("All sites"), filter.site.is_none())];
        choices.extend(sites.into_iter().map(|site| {
            let chosen = filter.site.as_ref() == Some(&site);
            choice(site, chosen)
        }));
        self.main.set_sites(model(choices));
        let site = filter.site.clone().unwrap_or_else(|| tr("Site"));
        self.main.set_site(site.into());

        let size_name = |least: u64| match least {
            0 => tr("Any size"),
            least => fill("Over {}", &[&round(least)]),
        };
        let sizes = SIZES.map(|least| choice(size_name(least), least == filter.least));
        self.main.set_sizes(model(sizes.into()));
        self.main.set_size(if filter.least == 0 {
            tr("Size").into()
        } else {
            // Short enough for the button.
            format!("≥ {}", round(filter.least)).into()
        });

        let (count, size, whole) = results.picked();
        let number = count.to_string();
        self.main.set_ready(count > 0);
        self.main.set_all_picked(results.all_picked());
        self.main.set_summary(
            match (count, size, whole) {
                (0, _, _) => String::new(),
                (_, 0, _) => fill("{} selected", &[&number]),
                (_, _, true) => fill("{} selected, {}", &[&number, &view::bytes(size)]),
                (_, _, false) => fill("{} selected, more than {}", &[&number, &view::bytes(size)]),
            }
            .into(),
        );

        let (note, failed) = self.note.borrow().clone().unwrap_or_else(|| {
            let asking = results.items.iter();
            let asking = asking.filter(|item| item.state == State::Asking).count();
            let note = if results.items.is_empty() {
                tr("Every file that a page or a text links to will show here.")
            } else if shown.is_empty() {
                tr("Nothing fits the filters.")
            } else if asking > 0 {
                fill("Asking servers: {} left", &[&asking.to_string()])
            } else {
                results.title.clone()
            };
            (note, false)
        });
        self.main.set_note(note.into());
        self.main.set_failed(failed);
        drop(results);
        self.shown.replace(shown);
    }
}

fn link(item: &Item) -> Link {
    let (status, tone) = status(&item.state);
    Link {
        name: item.found.name.as_str().into(),
        site: item.found.site().into(),
        status: status.into(),
        tone,
        picked: item.picked,
    }
}

fn status(state: &State) -> (String, Tone) {
    let told = match state {
        State::Unknown => return (String::new(), Tone::Off),
        State::Asking => return ("…".into(), Tone::Off),
        State::Told(status) => status,
    };
    match told {
        Status::Ready {
            size: Some(size), ..
        } => (view::bytes(*size), Tone::Off),
        Status::Ready { size: None, .. } => (tr("Size unknown"), Tone::Off),
        Status::Page => (tr("Web page"), Tone::Warn),
        Status::Refused => (tr("No access"), Tone::Warn),
        Status::Missing => (tr("Not found"), Tone::Bad),
        Status::Busy | Status::Private => (tr("Not checked"), Tone::Off),
        Status::Failed(code) => (fill("Error {}", &[&code.to_string()]), Tone::Bad),
        Status::Unreachable => (tr("No answer"), Tone::Bad),
    }
}

fn group_name(group: Group) -> String {
    match group {
        Group::Video => tr("Video"),
        Group::Audio => tr("Audio"),
        Group::Images => tr("Images"),
        Group::Archives => tr("Archives"),
        Group::Documents => tr("Documents"),
        Group::WebAssets => tr("Web files"),
        Group::Other => tr("Other"),
    }
}
