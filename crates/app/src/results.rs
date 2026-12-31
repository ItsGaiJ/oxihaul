//! What the link grabber found, and which of it the user wants. Knows nothing about
//! windows.

use std::collections::BTreeMap;

use oxihaul_engine::{Cookies, NewDownload, Sort};
use oxihaul_grabber::{Found, Group, Status, Url, referer};

/// Smallest sizes to choose from, in bytes. The first one is any.
pub const SIZES: [u64; 5] = [0, 100 << 10, 1 << 20, 10 << 20, 100 << 20];

/// Who asked, as the browser would tell a site.
#[derive(Clone, Debug, Default)]
pub struct Visit {
    /// The page with the links.
    pub page: Option<Url>,
    pub user_agent: Option<String>,
    /// A link on the site that these belong to, and the cookies. No other site gets
    /// them.
    pub cookies: Option<(Url, Cookies)>,
}

/// What came of looking at a page or a text.
#[derive(Clone, Debug, Default)]
pub struct Findings {
    pub title: String,
    pub visit: Visit,
    pub found: Vec<Found>,
    /// Whether someone made this list by hand, and so wants all of it.
    pub wanted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub found: Found,
    pub state: State,
    pub picked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Its server wasn't asked.
    Unknown,
    Asking,
    Told(Status),
}

impl Item {
    pub fn size(&self) -> Option<u64> {
        match &self.state {
            State::Told(Status::Ready { size, .. }) => *size,
            _ => None,
        }
    }

    fn is_no_file(&self) -> bool {
        matches!(self.state, State::Told(Status::Page | Status::Missing))
    }
}

/// Which of the results show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub group: Option<Group>,
    pub kind: Option<String>,
    pub site: Option<String>,
    pub least: u64,
    pub name: String,
}

impl Filter {
    fn lets_through(&self, item: &Item) -> bool {
        self.group.is_none_or(|group| item.found.group == group) && self.others(item)
    }

    /// Everything except the group.
    fn others(&self, item: &Item) -> bool {
        let found = &item.found;
        let text = self.name.trim().to_lowercase();
        self.kind.as_ref().is_none_or(|kind| found.kind() == *kind)
            && self.site.as_ref().is_none_or(|site| found.site() == site)
            && (self.least == 0 || item.size().is_some_and(|size| size >= self.least))
            && (text.is_empty() || found.name.to_lowercase().contains(&text))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Results {
    pub title: String,
    pub items: Vec<Item>,
    pub filter: Filter,
    visit: Visit,
    wanted: bool,
}

impl Results {
    pub fn new(findings: Findings) -> Self {
        // Someone who gives one link to a file wants that file.
        let wanted = findings.wanted;
        let only = findings.found.len() == 1;
        let items = findings.found.into_iter().map(|found| Item {
            picked: wanted || (only && found.is_file()),
            found,
            state: State::Unknown,
        });
        Self {
            title: findings.title,
            items: items.collect(),
            filter: Filter::default(),
            visit: findings.visit,
            wanted,
        }
    }

    /// Marks links as asked about, and gives those that weren't yet.
    pub fn ask(&mut self, wanted: impl Fn(&Item) -> bool) -> Vec<(usize, Url)> {
        let mut links = Vec::new();
        for (index, item) in self.items.iter_mut().enumerate() {
            if item.state == State::Unknown && wanted(item) {
                item.state = State::Asking;
                links.push((index, item.found.url.clone()));
            }
        }
        links
    }

    /// Takes in what a server said.
    pub fn tell(&mut self, index: usize, status: Status) {
        let Some(item) = self.items.get_mut(index) else {
            return;
        };
        if let Status::Ready { name, group, .. } = &status {
            if let Some(name) = name {
                item.found.name.clone_from(name);
                // The server decides, as in a browser.
                item.found.named = false;
            }
            if let Some(name) = name
                && let named = Group::by_name(name)
                && named != Group::Other
            {
                item.found.group = named;
            } else if item.found.group == Group::Other && item.found.kind().is_empty() {
                item.found.group = *group;
            }
        }
        item.state = State::Told(status);
        if self.wanted && item.is_no_file() {
            item.picked = false;
        }
    }

    /// The places of what the filter lets through.
    pub fn shown(&self) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        items
            .filter(|(_, item)| self.filter.lets_through(item))
            .map(|(index, _)| index)
            .collect()
    }

    /// The groups that have something, and how much.
    pub fn groups(&self) -> Vec<(Group, usize)> {
        let count = |group| {
            let items = self.items.iter();
            items.filter(|item| item.found.group == group).count()
        };
        let groups = Group::ALL.into_iter().map(|group| (group, count(group)));
        groups.filter(|(_, count)| *count > 0).collect()
    }

    /// The file types in the chosen group, the most common first.
    pub fn kinds(&self) -> Vec<String> {
        self.common(|item| Some(item.found.kind()).filter(|kind| !kind.is_empty()))
    }

    /// The same for the sites.
    pub fn sites(&self) -> Vec<String> {
        self.common(|item| Some(item.found.site().to_owned()))
    }

    fn common(&self, value: impl Fn(&Item) -> Option<String>) -> Vec<String> {
        let mut counts = BTreeMap::<String, usize>::new();
        let group = self.filter.group;
        for item in &self.items {
            if group.is_none_or(|group| item.found.group == group)
                && let Some(value) = value(item)
            {
                *counts.entry(value).or_default() += 1;
            }
        }
        let mut values: Vec<_> = counts.into_iter().collect();
        values.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        values.into_iter().map(|(value, _)| value).collect()
    }

    /// Shows another group. What it doesn't have can't be filtered for.
    pub fn choose_group(&mut self, group: Option<Group>) {
        self.filter.group = group;
        if let Some(kind) = &self.filter.kind
            && !self.kinds().contains(kind)
        {
            self.filter.kind = None;
        }
        if let Some(site) = &self.filter.site
            && !self.sites().contains(site)
        {
            self.filter.site = None;
        }
    }

    /// The same for the links whose servers are asked before anyone picks them.
    pub fn ask_early(&mut self) -> Vec<(usize, Url)> {
        let wanted = self.wanted;
        self.ask(|item| wanted || item.found.is_file())
    }

    pub fn visit(&self) -> &Visit {
        &self.visit
    }

    /// Picks everything that shows, except what turned out to be no file.
    pub fn pick_shown(&mut self, on: bool) {
        for index in self.shown() {
            let item = &mut self.items[index];
            item.picked = on && !item.is_no_file();
        }
    }

    /// How many are picked, and their size if it is known for all of them.
    pub fn picked(&self) -> (usize, u64, bool) {
        let picked = self.items.iter().filter(|item| item.picked);
        picked.fold((0, 0, true), |(count, sum, whole), item| {
            let size = item.size();
            (count + 1, sum + size.unwrap_or(0), whole && size.is_some())
        })
    }

    /// Whether everything that shows and can be picked at once is picked.
    pub fn all_picked(&self) -> bool {
        let shown = self.shown().into_iter().map(|index| &self.items[index]);
        let mut files = shown.filter(|item| !item.is_no_file()).peekable();
        files.peek().is_some() && files.all(|item| item.picked)
    }

    /// What was picked, ready to download. The folder comes with the category of
    /// each file, or is this one.
    pub fn downloads(&self, folder: &std::path::Path) -> Vec<NewDownload> {
        let picked = self.items.iter().filter(|item| item.picked);
        let new = picked.map(|item| {
            let url = &item.found.url;
            let own = |site: &Url| site.origin() == url.origin();
            let visit = &self.visit;
            let cookies = visit.cookies.as_ref().filter(|(site, _)| own(site));
            // Pages can't rename the files of other sites.
            let named = item.found.named && visit.page.as_ref().is_some_and(own);
            NewDownload {
                page_url: visit.page.as_ref().and_then(|page| referer(page, url)),
                user_agent: visit.user_agent.clone(),
                cookies: cookies.map(|(_, cookies)| cookies.clone()),
                file_name: named.then(|| item.found.name.clone()),
                sort: Sort::Folder,
                ..NewDownload::new(url.as_str(), folder)
            }
        });
        new.collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use oxihaul_grabber::{Finder, Place};

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn ready(size: u64) -> Status {
        Status::Ready {
            size: Some(size),
            name: None,
            group: Group::Other,
        }
    }

    fn results() -> Results {
        let page = url("https://a.test/page?x=1");
        let mut finder = Finder::for_page(&page);
        finder.link("/a.zip", Place::Link);
        finder.link("/B.MP4", Place::Link);
        finder.link("https://b.test/c.mp4", Place::Link);
        finder.named("/get?id=1", Place::Link, Some("Song.mp3"));
        finder.link("/about", Place::Link);
        Results::new(Findings {
            title: "Page".into(),
            visit: Visit {
                page: Some(page.clone()),
                user_agent: Some("Browser/1".into()),
                cookies: Some((page, Cookies::new("c=1"))),
            },
            found: finder.finish(),
            wanted: false,
        })
    }

    fn names(results: &Results) -> Vec<&str> {
        let shown = results.shown().into_iter();
        shown
            .map(|index| results.items[index].found.name.as_str())
            .collect()
    }

    #[test]
    fn filters_work_together() {
        let mut results = results();
        assert_eq!(names(&results).len(), 5);
        let groups = results.groups();
        assert_eq!(groups[0], (Group::Video, 2));
        assert_eq!(groups.len(), 4, "only those with something");

        results.choose_group(Some(Group::Video));
        assert_eq!(names(&results), ["B.MP4", "c.mp4"]);
        assert_eq!(results.kinds(), ["mp4"]);
        assert_eq!(results.sites(), ["a.test", "b.test"]);
        results.filter.name = " b.M".into();
        assert_eq!(names(&results), ["B.MP4"]);
        results.filter.site = Some("b.test".into());
        assert!(names(&results).is_empty());
        results.filter.name.clear();
        results.filter.kind = Some("mp4".into());
        assert_eq!(names(&results), ["c.mp4"]);

        // Another group has neither.
        results.choose_group(Some(Group::Archives));
        assert_eq!(names(&results), ["a.zip"]);
        assert_eq!((&results.filter.kind, &results.filter.site), (&None, &None));
    }

    #[test]
    fn sizes_count_once_they_are_known() {
        let mut results = results();
        results.filter.least = 1 << 20;
        assert!(names(&results).is_empty());
        results.tell(0, ready(5 << 20));
        results.tell(1, ready(5));
        results.tell(99, ready(1));
        assert_eq!(names(&results), ["a.zip"]);
        for item in &mut results.items[..2] {
            item.picked = true;
        }
        assert_eq!(results.picked(), (2, (5 << 20) + 5, true));
        assert!(results.all_picked(), "only what shows counts");
        results.items[2].picked = true;
        assert_eq!(results.picked(), (3, (5 << 20) + 5, false));

        // What is no file is left out.
        results.filter.least = 0;
        results.tell(3, Status::Missing);
        results.pick_shown(true);
        assert_eq!(results.picked().0, 4);
        assert!(results.all_picked());
        results.pick_shown(false);
        assert_eq!(results.picked().0, 0);
        assert!(!results.all_picked());
    }

    #[test]
    fn servers_correct_names_and_groups() {
        let mut results = results();
        let named = |name: &str, group| Status::Ready {
            size: None,
            name: Some(name.into()),
            group,
        };
        results.tell(3, named("Real.flac", Group::Audio));
        results.tell(4, named("setup.exe", Group::Other));
        assert_eq!(results.items[3].found.name, "Real.flac");
        assert_eq!(results.items[4].found.name, "setup.exe");
        // The type says more than nothing, but less than a name.
        let mut other = self::results();
        let typed = Status::Ready {
            size: None,
            name: None,
            group: Group::Documents,
        };
        other.tell(4, typed.clone());
        other.tell(0, typed);
        assert_eq!(other.items[4].found.group, Group::Documents);
        assert_eq!(other.items[0].found.group, Group::Archives);
    }

    #[test]
    fn every_server_is_asked_once() {
        let mut results = results();
        let links = results.ask(|item| item.found.is_file());
        assert_eq!(links.len(), 4);
        assert_eq!(results.items[4].state, State::Unknown);
        assert!(results.ask(|item| item.found.is_file()).is_empty());
        assert_eq!(results.ask(|_| true).len(), 1);
    }

    #[test]
    fn a_list_made_by_hand_is_wanted_whole() {
        let mut finder = Finder::new();
        finder.text("https://a.test/get?id=1\nhttps://a.test/a.zip\nhttps://a.test/about");
        let mut results = Results::new(Findings {
            title: String::new(),
            visit: Visit::default(),
            found: finder.finish(),
            wanted: true,
        });
        assert_eq!(results.ask_early().len(), 3);
        assert!(results.items.iter().all(|item| item.picked));
        // Except what turns out to be a page or gone.
        results.tell(2, Status::Page);
        let picked: Vec<_> = results.items.iter().map(|item| item.picked).collect();
        assert_eq!(picked, [true, true, false]);
        assert_eq!(results.downloads(Path::new("downloads")).len(), 2);

        // Of a page's links, the user picks some.
        let mut results = self::results();
        assert_eq!(results.ask_early().len(), 4);
        assert!(!results.items.iter().any(|item| item.picked));
    }

    #[test]
    fn only_the_own_site_gets_the_cookies() {
        let mut results = results();
        for item in &mut results.items[..4] {
            item.picked = true;
        }
        let new = results.downloads(Path::new("downloads"));
        assert_eq!(new.len(), 4);
        assert_eq!(new[0].page_url.as_deref(), Some("https://a.test/page?x=1"));
        assert!(new[0].cookies.is_some() && new[0].file_name.is_none());
        assert_eq!(new[2].page_url.as_deref(), Some("https://a.test/"));
        assert!(new[2].cookies.is_none(), "b.test is another site");
        assert_eq!(new[3].file_name.as_deref(), Some("Song.mp3"));
        assert!(new.iter().all(|one| one.sort == Sort::Folder));
    }
}
