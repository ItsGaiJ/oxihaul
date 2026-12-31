//! What the menus of the main window hold. The tray icon has its own, drawn by
//! the system.

use crate::ui::{Action, Row};
use crate::words::tr;

/// One menu, or one that opens inside another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Main,
    Show,
    Limits,
    Download,
    Categories,
}

impl Page {
    /// The one it opened from.
    pub fn parent(self) -> Option<Self> {
        match self {
            Self::Main | Self::Download => None,
            Self::Show | Self::Limits => Some(Self::Main),
            Self::Categories => Some(Self::Download),
        }
    }

    fn title(self) -> String {
        match self {
            Self::Main | Self::Download => tr("Menu"),
            Self::Show => tr("Show"),
            Self::Limits => tr("Speed limit"),
            Self::Categories => tr("Category"),
        }
    }
}

/// What choosing an item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deed {
    Turn(Page),
    PauseAll,
    ResumeAll,
    /// These three take a place in a list.
    Filter(i32),
    Limit(i32),
    Category(i32),
    Grabber,
    Settings,
    Quit,
    Pause,
    Resume,
    QueueFirst,
    OpenFile,
    OpenFolder,
    CopyLink,
    ReplaceLink,
    Restart,
    Remove,
    DeleteFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub deed: Deed,
    pub chosen: bool,
    /// Whether a line sets it apart from the ones above.
    pub apart: bool,
}

fn item(title: String, deed: Deed) -> Item {
    Item {
        title,
        deed,
        chosen: false,
        apart: false,
    }
}

fn apart(title: String, deed: Deed) -> Item {
    Item {
        apart: true,
        ..item(title, deed)
    }
}

pub fn main() -> Vec<Item> {
    let turn = |page: Page| item(page.title(), Deed::Turn(page));
    vec![
        item(tr("Pause all"), Deed::PauseAll),
        item(tr("Resume all"), Deed::ResumeAll),
        turn(Page::Show),
        turn(Page::Limits),
        apart(tr("Link grabber…"), Deed::Grabber),
        item(tr("Settings…"), Deed::Settings),
        // Always here, for desktops without a tray.
        item(tr("Quit"), Deed::Quit),
    ]
}

/// The menu for one download.
pub fn download(row: &Row) -> Vec<Item> {
    let mut items = Vec::new();
    match row.action {
        Action::Pause => items.push(item(tr("Pause"), Deed::Pause)),
        Action::Resume if row.waiting => items.push(item(tr("Start now"), Deed::Resume)),
        Action::Resume => items.push(item(tr("Resume"), Deed::Resume)),
        Action::Restart | Action::None => {}
    }
    if row.waiting {
        items.push(item(tr("Move to the front"), Deed::QueueFirst));
        items.push(item(tr("Take out of the queue"), Deed::Pause));
    }
    if !row.unfinished {
        items.push(item(tr("Open file"), Deed::OpenFile));
    }
    items.push(item(tr("Open folder"), Deed::OpenFolder));
    items.push(item(tr("Copy link"), Deed::CopyLink));
    if row.unfinished {
        items.push(item(tr("Replace link…"), Deed::ReplaceLink));
    }
    items.push(item(Page::Categories.title(), Deed::Turn(Page::Categories)));
    if row.unfinished {
        items.push(apart(tr("Start again…"), Deed::Restart));
        items.push(item(tr("Remove…"), Deed::Remove));
    } else {
        items.push(apart(tr("Remove from list"), Deed::Remove));
        items.push(item(tr("Delete file…"), Deed::DeleteFile));
    }
    items
}

/// A menu to pick one of several things from. If it takes the place of the menu it
/// opened from, the way back is on top.
pub fn choices(
    page: Page,
    replaces: bool,
    choices: impl IntoIterator<Item = (String, bool)>,
    deed: fn(i32) -> Deed,
) -> Vec<Item> {
    let back = page.parent().filter(|_| replaces);
    let mut items: Vec<Item> = back
        .map(|back| item(page.title(), Deed::Turn(back)))
        .into_iter()
        .collect();
    items.extend((0..).zip(choices).map(|(index, (title, chosen))| Item {
        chosen,
        apart: index == 0 && back.is_some(),
        ..item(title, deed(index))
    }));
    items
}

/// Where a menu is asked for, in the pixels of the screen.
#[derive(Clone, Copy, Debug)]
pub struct Spot {
    pub x: i32,
    /// Where it starts, and where it ends if it has to open upwards.
    pub below: i32,
    pub above: i32,
    /// Whether `x` is its right side.
    pub right: bool,
}

/// The place for a menu, so that all of it is on the screen.
pub fn place(spot: Spot, (width, height): (i32, i32), screen: (i32, i32, i32, i32)) -> (i32, i32) {
    let (left, top, right, bottom) = screen;
    let x = if spot.right { spot.x - width } else { spot.x };
    let y = if spot.below + height > bottom {
        spot.above - height
    } else {
        spot.below
    };
    (
        x.min(right - width).max(left),
        y.min(bottom - height).max(top),
    )
}

/// The place for a menu beside the one that it opens from: to its right, or to its
/// left where there is no room. `from` has the left, the right and the height of the
/// line that leads there.
pub fn place_beside(
    (left, right, y): (i32, i32, i32),
    (width, height): (i32, i32),
    screen: (i32, i32, i32, i32),
) -> (i32, i32) {
    let x = if right + width > screen.2 && left - width >= screen.0 {
        left - width
    } else {
        right.min(screen.2 - width).max(screen.0)
    };
    (x, y.min(screen.3 - height).max(screen.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deeds(items: &[Item]) -> Vec<Deed> {
        items.iter().map(|one| one.deed).collect()
    }

    #[test]
    fn a_download_only_gets_what_works_for_it() {
        let finished = deeds(&download(&Row::default()));
        assert!(finished.contains(&Deed::OpenFile) && finished.contains(&Deed::DeleteFile));
        assert!(!finished.contains(&Deed::Restart) && !finished.contains(&Deed::ReplaceLink));

        let running = Row {
            action: Action::Pause,
            unfinished: true,
            ..Row::default()
        };
        let running = deeds(&download(&running));
        assert_eq!(running[0], Deed::Pause);
        assert!(!running.contains(&Deed::OpenFile) && !running.contains(&Deed::DeleteFile));

        let waiting = Row {
            action: Action::Resume,
            unfinished: true,
            waiting: true,
            ..Row::default()
        };
        let waiting = deeds(&download(&waiting));
        assert_eq!(waiting[..3], [Deed::Resume, Deed::QueueFirst, Deed::Pause]);
    }

    #[test]
    fn a_list_starts_with_the_way_back_if_it_needs_one() {
        let two = [("a".to_owned(), false), ("b".to_owned(), true)];
        let items = choices(Page::Limits, true, two.clone(), Deed::Limit);
        let expected = [Deed::Turn(Page::Main), Deed::Limit(0), Deed::Limit(1)];
        assert_eq!(deeds(&items), expected);
        assert!(items[2].chosen && !items[1].chosen && !items[0].chosen);
        // Beside the other menu, nobody needs a way back.
        let items = choices(Page::Limits, false, two, Deed::Limit);
        assert_eq!(deeds(&items), expected[1..]);
        assert!(!items[0].apart);
    }

    #[test]
    fn a_second_menu_opens_to_the_right_if_it_can() {
        let screen = (0, 0, 1000, 800);
        assert_eq!(
            place_beside((300, 484, 100), (180, 150), screen),
            (484, 100)
        );
        assert_eq!(
            place_beside((800, 984, 100), (180, 150), screen),
            (620, 100)
        );
        // Not below the screen, and never off it on a very small one.
        assert_eq!(
            place_beside((300, 484, 780), (180, 150), screen),
            (484, 650)
        );
        assert_eq!(
            place_beside((10, 190, 0), (180, 150), (0, 0, 300, 200)),
            (120, 0)
        );
    }

    #[test]
    fn a_menu_stays_on_the_screen() {
        let screen = (0, 0, 1000, 800);
        let button = Spot {
            x: 300,
            below: 130,
            above: 100,
            right: true,
        };
        assert_eq!(place(button, (180, 150), screen), (120, 130));
        // Above the button, so it doesn't cover it.
        let low = Spot {
            below: 730,
            above: 700,
            ..button
        };
        assert_eq!(place(low, (180, 150), screen), (120, 550));
        let corner = Spot {
            x: 990,
            below: 10,
            above: 10,
            right: false,
        };
        assert_eq!(place(corner, (180, 150), screen), (820, 10));
        // On a screen left of the first one.
        let left = Spot { x: -1300, ..corner };
        assert_eq!(place(left, (180, 150), (-1280, 0, 0, 720)), (-1280, 10));
    }
}
