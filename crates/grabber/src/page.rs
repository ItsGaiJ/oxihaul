//! Reads a page whose link was pasted. Pages in the browser are read there, where
//! scripts have already done their work.

use std::cell::RefCell;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use html5ever::Attribute;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::{Rawtext, Rcdata, ScriptData};
use html5ever::tokenizer::{
    BufferQueue, StartTag, Tag, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use regex::Regex;
use reqwest::Url;

use crate::{Finder, Found, Place};

/// How much of a page is read at once, and how long all of it may take. Only a page
/// made to be slow needs longer, and then the rest is left out.
const PART: usize = 16 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);

/// What is on a page.
#[derive(Clone, Debug)]
pub struct Page {
    /// Where the page really was, after every redirect.
    pub url: Url,
    pub title: String,
    pub found: Vec<Found>,
}

/// Links in markup that is itself part of a script or a comment.
static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:href|src|poster|data-[\w-]+)\s*=\s*\\?["']([^"'\\<>\s]+)"#)
        .expect("the pattern is right")
});

static STYLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)url\(\s*["']?([^"')]+)|@import\s+["']([^"']+)"#)
        .expect("the pattern is right")
});

impl Page {
    pub fn read(url: &Url, html: &str) -> Self {
        let reader = Tokenizer::new(Reader::default(), TokenizerOpts::default());
        let give_up = Instant::now() + PATIENCE;
        let mut rest = html;
        while !rest.is_empty() && Instant::now() < give_up {
            let mut end = rest.len().min(PART);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            let input = BufferQueue::default();
            input.push_back(StrTendril::from(&rest[..end]));
            // It stops after each script, which a browser would run now.
            while !input.is_empty() {
                let _ = reader.feed(&input);
            }
            rest = &rest[end..];
        }
        reader.end();
        let parts = reader.sink.parts.into_inner();

        let mut finder = Finder::for_page(url);
        // Where relative links start has to be known before the first one.
        let base = parts.iter().find_map(|part| match part {
            Part::Start(tag) if &*tag.name == "base" => url.join(value(tag, "href")?).ok(),
            _ => None,
        });
        if base.is_some() {
            finder.base = base;
        }
        let mut title = String::new();
        let mut text = String::new();
        // What the text belongs to, and the player that a `source` is for.
        let mut inside = String::new();
        let mut player = None;
        for part in &parts {
            match part {
                Part::Start(tag) => {
                    let name = &*tag.name;
                    if !is_joined(name) {
                        text.push('\n');
                    }
                    if is_special(name) {
                        name.clone_into(&mut inside);
                    }
                    match name {
                        "video" => player = Some(Place::Video),
                        "audio" => player = Some(Place::Audio),
                        _ => {}
                    }
                    read_tag(&mut finder, tag, player);
                }
                Part::End(name) => {
                    if !is_joined(name) {
                        text.push('\n');
                    }
                    if *name == inside {
                        inside.clear();
                    }
                    if matches!(name.as_str(), "video" | "audio") {
                        player = None;
                    }
                }
                Part::Comment(comment) => read_script(&mut finder, comment),
                Part::Text(part) => match inside.as_str() {
                    "script" => read_script(&mut finder, part),
                    "style" => read_style(&mut finder, part),
                    "title" => title.push_str(part),
                    _ => text.push_str(part),
                },
            }
        }
        finder.text(&text);
        Self {
            url: url.clone(),
            title: title.split_whitespace().collect::<Vec<_>>().join(" "),
            found: finder.finish(),
        }
    }
}

/// A piece of a page.
#[derive(Debug)]
enum Part {
    Start(Tag),
    End(String),
    Text(String),
    Comment(String),
}

/// Keeps the pieces of a page, without a tree.
#[derive(Default)]
struct Reader {
    parts: RefCell<Vec<Part>>,
}

impl TokenSink for Reader {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let mut parts = self.parts.borrow_mut();
        match token {
            Token::TagToken(tag) if tag.kind == StartTag => {
                let next = match &*tag.name {
                    "script" => TokenSinkResult::RawData(ScriptData),
                    "style" => TokenSinkResult::RawData(Rawtext),
                    "title" | "textarea" => TokenSinkResult::RawData(Rcdata),
                    _ => TokenSinkResult::Continue,
                };
                parts.push(Part::Start(tag));
                return next;
            }
            Token::TagToken(tag) => parts.push(Part::End(tag.name.to_string())),
            Token::CommentToken(comment) => parts.push(Part::Comment(comment.into())),
            Token::CharacterTokens(text) => {
                // A long script comes in several pieces, and a link can be in two.
                if let Some(Part::Text(before)) = parts.last_mut() {
                    before.push_str(&text);
                } else {
                    parts.push(Part::Text(text.into()));
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// These can stand in the middle of a link.
fn is_joined(tag: &str) -> bool {
    matches!(
        tag,
        "wbr" | "b" | "i" | "u" | "s" | "em" | "strong" | "span" | "font"
    )
}

/// The text of these isn't on the page.
fn is_special(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "title")
}

fn value<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    let same = |attribute: &&Attribute| &*attribute.name.local == name;
    tag.attrs.iter().find(same).map(|found| &*found.value)
}

fn read_script(finder: &mut Finder, script: &str) {
    for link in MARKUP.captures_iter(script) {
        finder.link(&link[1], Place::Text);
    }
    finder.text(script);
}

fn read_style(finder: &mut Finder, style: &str) {
    for link in STYLE.captures_iter(style) {
        let link = link.get(1).or_else(|| link.get(2));
        if let Some(link) = link {
            finder.link(link.as_str(), Place::Asset);
        }
    }
}

fn read_tag(finder: &mut Finder, tag: &Tag, player: Option<Place>) {
    let name = &*tag.name;
    let place = match name {
        "img" | "image" | "input" => Place::Image,
        "video" => Place::Video,
        "audio" => Place::Audio,
        "source" => player.unwrap_or(Place::Image),
        "script" | "track" => Place::Asset,
        "link" => match value(tag, "rel").map(str::to_ascii_lowercase) {
            Some(rel) if rel.contains("icon") => Place::Image,
            Some(rel) if rel.contains("dns-prefetch") || rel.contains("preconnect") => return,
            Some(rel)
                if ["style", "load", "manifest"]
                    .iter()
                    .any(|r| rel.contains(r)) =>
            {
                Place::Asset
            }
            _ => Place::Link,
        },
        _ => Place::Link,
    };
    for attribute in &tag.attrs {
        let text = &*attribute.value;
        match &*attribute.name.local {
            "href" if name == "base" => {}
            "href" => finder.named(text, place, value(tag, "download")),
            "src" | "xlink:href" => finder.link(text, place),
            "poster" | "background" => finder.link(text, Place::Image),
            "data" if name == "object" => finder.link(text, Place::Link),
            "srcset" | "imagesrcset" | "data-srcset" | "data-lazy-srcset" => {
                for link in srcset(text) {
                    finder.link(link, Place::Image);
                }
            }
            "action" if name == "form" && !posts(tag) => finder.link(text, Place::Link),
            "content" if name == "meta" => read_meta(finder, tag, text),
            "style" => read_style(finder, text),
            own if own.starts_with("data-") && looks_like_link(text) => finder.link(text, place),
            _ => finder.text(text),
        }
    }
}

/// Opening the link of such a form does something else than sending it.
fn posts(form: &Tag) -> bool {
    value(form, "method").is_some_and(|method| method.trim().eq_ignore_ascii_case("post"))
}

/// What a page tells other sites to show, such as `og:video`.
fn read_meta(finder: &mut Finder, meta: &Tag, text: &str) {
    let name = value(meta, "property").or_else(|| value(meta, "name"));
    let name = name.unwrap_or_default().to_ascii_lowercase();
    let place = [
        ("image", Place::Image),
        ("video", Place::Video),
        ("audio", Place::Audio),
    ];
    let place = place.iter().find(|(kind, _)| {
        ["og:", "twitter:"]
            .iter()
            .filter_map(|start| name.strip_prefix(start))
            .filter_map(|rest| rest.strip_prefix(kind))
            .any(|rest| matches!(rest, "" | ":url" | ":secure_url" | ":src"))
    });
    match place {
        Some((_, place)) => finder.link(text, *place),
        None => finder.text(text),
    }
}

/// The links in a list such as `a.jpg 1x, b.jpg 2x`. They can hold commas.
fn srcset(list: &str) -> impl Iterator<Item = &str> {
    let mut rest = list;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let link = &rest[..end];
        rest = &rest[end..];
        let whole = link.trim_end_matches(',');
        if whole.len() == link.len() {
            // Skips the size after the link.
            rest = rest.find(',').map_or("", |comma| &rest[comma..]);
        }
        (!whole.is_empty()).then_some(whole)
    })
}

/// Pages keep all sorts of things in their own attributes.
fn looks_like_link(value: &str) -> bool {
    let value = value.trim();
    let starts = ["http://", "https://", "/", "./", "../"];
    !value.contains(|c: char| c.is_whitespace() || "{}<>\"".contains(c))
        && (starts.iter().any(|start| value.starts_with(start))
            || crate::group::kind(value.split(['?', '#']).next().unwrap_or_default()).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(html: &str) -> Vec<String> {
        let page = Page::read(&Url::parse("http://a.test/dir/").unwrap(), html);
        let found = page.found.into_iter();
        found.map(|found| found.url.into()).collect()
    }

    #[test]
    fn reads_lists_of_pictures() {
        let links = |list| srcset(list).collect::<Vec<_>>();
        assert_eq!(links("a.jpg 1x, b.jpg 2x"), ["a.jpg", "b.jpg"]);
        assert_eq!(links("a,b.jpg 1x,c.jpg 2x"), ["a,b.jpg", "c.jpg"]);
        assert_eq!(links(" a.jpg, b.jpg "), ["a.jpg", "b.jpg"]);
        assert!(links(" , ").is_empty());
    }

    #[test]
    fn a_base_counts_for_every_link() {
        let html = "<a href=x.zip>x</a><base href='/files/'><base href='/no/'>";
        assert_eq!(read(html), ["http://a.test/files/x.zip"]);
    }

    #[test]
    fn values_that_are_not_links_are_left_out() {
        for html in [
            "<div data-count=5 data-name=menu data-json='{\"a\":1}'>",
            "<form method=POST action=/delete><button></form>",
            "<link rel=preconnect href=//cdn.test>",
            "<meta property=og:image:width content=200>",
            "<a name=x>",
        ] {
            assert!(read(html).is_empty(), "{html}");
        }
        assert_eq!(
            read("<div data-file=b.mp4 data-page=/c?d=1>"),
            ["http://a.test/dir/b.mp4", "http://a.test/c?d=1"]
        );
    }

    #[test]
    fn broken_and_deep_pages_are_no_problem() {
        let start = Instant::now();
        read(&"<div><b>".repeat(200_000));
        assert!(start.elapsed() < Duration::from_secs(30));
        let long = format!("<script>'{}http://b.test/c.zip'", " ".repeat(PART - 14));
        assert_eq!(read(&long), ["http://b.test/c.zip"], "cut in the middle");
        read("<a href='http://[bad'>\u{0}<img srcset=',,,'><base href='::'>");
        let page = Page::read(
            &Url::parse("http://a.test/").unwrap(),
            "<title> A &amp; B </title>",
        );
        assert_eq!(page.title, "A & B");
    }
}
