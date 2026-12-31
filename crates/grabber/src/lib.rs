//! Finds links in pages and in text, sorts them, and asks servers how large the
//! files behind them are.
//!
//! It never follows the links of a page: one page at a time. Everything it reads
//! comes from outside.

mod check;
mod group;
mod page;
mod text;

use std::collections::HashMap;

pub use check::{Checker, Status};
pub use group::Group;
pub use page::Page;
pub use reqwest::Url;

/// More than any useful page has. The rest is left out.
pub const MOST_LINKS: usize = 10_000;
/// Longer ones are nearly always data, not a link.
pub const LONGEST_LINK: usize = 8 * 1024;

/// Where a page has a link. It says what the file is, if its name doesn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The text of a page or a script.
    Text,
    /// Something to click.
    Link,
    Image,
    Video,
    Audio,
    /// Styles, scripts, fonts, and what the page loaded in the background.
    Asset,
}

/// A link that was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Always `http` or `https`.
    pub url: Url,
    /// Safe to use, whatever the page says.
    pub name: String,
    /// The page chose the name. Otherwise it is only what the link suggests.
    pub named: bool,
    pub group: Group,
}

impl Found {
    /// The site without `www.`.
    pub fn site(&self) -> &str {
        site(&self.url)
    }

    /// The type of the file, such as `zip`. Empty if the name doesn't tell.
    pub fn kind(&self) -> String {
        group::kind(&self.name).unwrap_or_default()
    }

    /// Whether the link looks like a file. The others are mostly pages.
    pub fn is_file(&self) -> bool {
        self.named
            || self.group != Group::Other
            || group::kind(&self.name).is_some()
            || group::sounds_like_a_file(&self.url)
    }
}

pub fn site(url: &Url) -> &str {
    let host = url.host_str().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host)
}

/// Collects links, each only once.
#[derive(Debug, Default)]
pub struct Finder {
    /// Where relative links start.
    base: Option<Url>,
    /// The page itself, which isn't worth listing.
    page: Option<String>,
    found: Vec<Found>,
    places: HashMap<String, usize>,
}

impl Finder {
    /// For the text of someone who has no page.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_page(page: &Url) -> Self {
        Self {
            base: Some(page.clone()),
            page: Some(key(page)),
            ..Self::default()
        }
    }

    pub fn finish(self) -> Vec<Found> {
        self.found
    }

    /// Adds a link as it is in a page, where it can be relative.
    pub fn link(&mut self, text: &str, place: Place) {
        self.named(text, place, None);
    }

    /// The same, with the name that the page wants for the file.
    pub fn named(&mut self, text: &str, place: Place, name: Option<&str>) {
        let text = text.trim();
        if text.is_empty() || text.len() > LONGEST_LINK || text.starts_with('#') {
            return;
        }
        let url = match &self.base {
            Some(base) => base.join(text),
            None => Url::parse(text),
        };
        if let Ok(url) = url {
            self.add(url, place, name);
        }
    }

    /// Finds every web address in a text, also in the ways in which scripts write
    /// them.
    pub fn text(&mut self, text: &str) {
        for link in text::links(text) {
            if let Ok(url) = Url::parse(&link) {
                self.add(url, Place::Text, None);
            }
        }
    }

    fn add(&mut self, mut url: Url, place: Place, name: Option<&str>) {
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return;
        }
        // Servers never see this part, so it's the same file.
        url.set_fragment(None);
        // Such as a page that counts clicks: `/go?to=https%3A%2F%2F…`.
        for inner in text::inside(url.as_str()) {
            if let Ok(inner) = Url::parse(&inner) {
                self.add_one(inner, place, None);
            }
        }
        self.add_one(url, place, name);
    }

    fn add_one(&mut self, mut url: Url, place: Place, name: Option<&str>) {
        url.set_fragment(None);
        let key = key(&url);
        if self.page.as_ref() == Some(&key) {
            return;
        }
        let wanted = name.map(str::trim).filter(|name| !name.is_empty());
        let wanted = wanted.map(oxihaul_engine::safe_name);
        if let Some(&at) = self.places.get(&key) {
            let known = &mut self.found[at];
            // A picture can also be a link, and that says less about it.
            if !known.named
                && let Some(name) = wanted
            {
                known.name = name;
                known.named = true;
            }
            if matches!(known.group, Group::Other | Group::WebAssets) {
                let group = Group::of(&known.name, place);
                if group != Group::Other {
                    known.group = group;
                }
            }
            return;
        }
        if self.found.len() >= MOST_LINKS {
            return;
        }
        let named = wanted.is_some();
        let name = wanted.unwrap_or_else(|| group::name(&url));
        self.places.insert(key, self.found.len());
        self.found.push(Found {
            group: Group::of(&name, place),
            name,
            named,
            url,
        });
    }
}

/// The same for two ways to write one link: `%7E` is `~`, and `%c3` is `%C3`.
fn key(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    let text = url.as_str();
    let mut key = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        key.push_str(before);
        let code = after.get(..2).filter(|code| code.len() == 2);
        if let Some(byte) = code.and_then(|code| u8::from_str_radix(code, 16).ok()) {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                key.push(char::from(byte));
            } else {
                key.push_str(&format!("%{byte:02X}"));
            }
            rest = &after[2..];
        } else {
            key.push('%');
            rest = after;
        }
    }
    key.push_str(rest);
    key
}

/// What a server may know about the page that a link was on: the same as from a
/// browser. Other sites only learn the name of the site.
pub fn referer(page: &Url, link: &Url) -> Option<String> {
    if page.scheme() == "https" && link.scheme() != "https" {
        return None;
    }
    if page.origin() == link.origin() {
        let mut page = page.clone();
        page.set_fragment(None);
        let _ = page.set_username("");
        let _ = page.set_password(None);
        return Some(page.into());
    }
    Some(format!("{}/", page.origin().ascii_serialization()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn each_file_is_listed_once() {
        let page = url("https://a.test/dir/page");
        let mut finder = Finder::for_page(&page);
        for link in [
            "b~.zip",
            "/dir/b%7e.zip",
            "https://a.test/dir/b~.zip#part",
            " ./b%7E.zip ",
            // Not worth listing.
            "#top",
            "page#top",
            "",
            "javascript:void(0)",
            "mailto:a@a.test",
            "data:,a",
            "ftp://a.test/c.zip",
        ] {
            finder.link(link, Place::Link);
        }
        let found = finder.finish();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "b~.zip");
        assert_eq!(found[0].group, Group::Archives);
        // These are different files.
        assert_ne!(key(&url("http://a/b%2Fc")), key(&url("http://a/b/c")));
        assert_ne!(key(&url("http://a/B")), key(&url("http://a/b")));
        assert_eq!(key(&url("http://a/%é%")), key(&url("http://a/%%c3%a9%")));
    }

    #[test]
    fn a_picture_that_is_also_a_link_stays_a_picture() {
        let mut finder = Finder::for_page(&url("https://a.test/"));
        finder.link("/show?id=3", Place::Link);
        finder.link("/show?id=3", Place::Image);
        finder.link("/get?id=4", Place::Link);
        finder.named("/get?id=4", Place::Link, Some("../song.mp3"));
        let found = finder.finish();
        assert_eq!(found[0].group, Group::Images);
        assert_eq!(found[1].group, Group::Audio);
        assert!(found[1].named);
        assert_eq!(found[1].name, "song.mp3");
    }

    #[test]
    fn a_huge_page_is_cut_off() {
        let mut finder = Finder::for_page(&url("https://a.test/"));
        for number in 0..MOST_LINKS + 5 {
            finder.link(&format!("/{number}"), Place::Link);
        }
        finder.link(&"a".repeat(LONGEST_LINK + 1), Place::Link);
        assert_eq!(finder.finish().len(), MOST_LINKS);
    }

    #[test]
    fn other_sites_learn_only_where_the_link_was() {
        let page = url("https://me:pw@a.test/private?x=1#y");
        let told = |link| referer(&page, &url(link));
        assert_eq!(
            told("https://a.test/b").as_deref(),
            Some("https://a.test/private?x=1")
        );
        assert_eq!(told("https://b.test/b").as_deref(), Some("https://a.test/"));
        assert_eq!(told("http://a.test/b"), None);
    }
}
