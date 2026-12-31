//! Finds web addresses in any text: messages, pages and scripts.

use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use regex::{Captures, Regex};

use crate::LONGEST_LINK;

/// The start of a link. Scripts can write `:` and `/` in several ways, and people
/// write `hxxp` so that a link can't be clicked.
const START: &str =
    r"(?i:h(?:tt|xx)ps?)(?::|%3A|%253A|\\u003A|\\x3A)(?:/|\\/|%2F|%252F|\\u002F|\\x2F){2}";

/// Any start of a link, or `aHR0c`, which is `http` in Base64.
static STARTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?P<link>{START})|(?P<www>(?i:www)\.[[:alnum:]])|(?P<base64>aHR0c[0-9A-Za-z+/_-]{{8,}})"
    ))
    .expect("the pattern is right")
});

static INNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(START).expect("the pattern is right"));

static CODES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\\u(?P<long>[0-9a-fA-F]{4})|\\x(?P<short>[0-9a-fA-F]{2})|\\/|&(?i:amp|#38|#x26);")
        .expect("the pattern is right")
});

/// Every link in a text, in its order. The same one can come several times.
pub fn links(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = STARTS.captures_at(text, from) {
        let whole = start.get(0).expect("the whole match is always there");
        let before = text[..whole.start()].chars().next_back();
        if start.name("base64").is_some() {
            from = whole.end();
            found.extend(decode(whole.as_str()));
            continue;
        }
        let www = start.name("www").is_some();
        if www && before.is_some_and(|c| c.is_alphanumeric() || "/.@-_".contains(c)) {
            from = whole.end();
            continue;
        }
        let end = whole.end() + length(&text[whole.end()..], before);
        from = end;
        let link = &text[whole.start()..end];
        if link.len() > LONGEST_LINK || is_unfinished(link) {
            continue;
        }
        let link = readable(link);
        let link = trim_end(&link);
        found.push(if www {
            format!("http://{link}")
        } else {
            // Without its `x`.
            let rest = link.split_once(':').map_or("", |(_, rest)| rest);
            let safe = link[..5].ends_with(['s', 'S']);
            format!("http{}:{rest}", if safe { "s" } else { "" })
        });
    }
    found
}

/// A template in a script isn't a link yet, and pages shorten long links.
fn is_unfinished(link: &str) -> bool {
    ["${", "{{", "...", "…"]
        .iter()
        .any(|sign| link.contains(sign))
}

/// The links that another one holds, for example as the page to go to next.
pub fn inside(link: &str) -> Vec<String> {
    // Its own start doesn't count.
    let Some((_, rest)) = link.split_once("://") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if INNER.is_match(rest) {
        for part in rest.split(['?', '&']) {
            found.extend(INNER.find(part).map(|start| &part[start.start()..]));
        }
    }
    let mut found: Vec<String> = found.into_iter().flat_map(links).collect();
    if rest.contains("aHR0c") {
        let coded = STARTS.captures_iter(rest);
        let coded = coded.filter_map(|start| decode(start.name("base64")?.as_str()));
        found.extend(coded);
    }
    found
}

/// How much of a text still belongs to a link.
fn length(text: &str, before: Option<char>) -> usize {
    let quote = before.filter(|c| *c == '\'' || *c == '`');
    let mut last = ' ';
    // Brackets that the link itself opened.
    let (mut round, mut square) = (0u32, 0u32);
    for (at, c) in text.char_indices() {
        let rest = &text[at + c.len_utf8()..];
        let ends = match c {
            '"' | '<' | '>' | '|' | '^' | '`' => true,
            _ if c.is_whitespace() || c.is_control() || Some(c) == quote => true,
            // `\"` ends a text inside another one.
            '\'' | 'n' | 'r' | 't' | '\\' if last == '\\' => true,
            // As in `[url]…[/url]` and `[text](…)`.
            '[' => rest.starts_with('/'),
            ']' => square == 0,
            ')' => round == 0 && before == Some('('),
            // The next one in a list.
            ',' | ';' => INNER.find(rest).is_some_and(|next| next.start() == 0),
            '&' => ["quot;", "lt;", "gt;", "#39;", "apos;"]
                .iter()
                .any(|sign| rest.starts_with(sign)),
            _ => false,
        };
        if ends {
            return if last == '\\' { at - 1 } else { at };
        }
        match c {
            '(' => round += 1,
            ')' => round = round.saturating_sub(1),
            '[' => square += 1,
            ']' => square -= 1,
            _ => {}
        }
        last = c;
    }
    text.len()
}

/// Removes what a sentence or a script puts after a link.
fn trim_end(link: &str) -> &str {
    let mut link = link;
    while let Some(last) = link.chars().next_back() {
        let extra = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '\\' | '}' => true,
            // Part of the link if it was opened there: `/wiki/Rust_(language)`.
            ')' => link.matches(')').count() > link.matches('(').count(),
            _ => false,
        };
        if !extra {
            break;
        }
        link = &link[..link.len() - last.len_utf8()];
    }
    link
}

/// Undoes what scripts and pages do to a link.
fn readable(link: &str) -> String {
    let plain = CODES.replace_all(link, |code: &Captures<'_>| {
        let number = code.name("long").or_else(|| code.name("short"));
        match number {
            Some(number) => u32::from_str_radix(number.as_str(), 16)
                .ok()
                .and_then(char::from_u32)
                .map_or_else(|| code[0].to_owned(), String::from),
            None => code[0]
                .chars()
                .next_back()
                .map_or_else(String::new, |last| {
                    String::from(if last == ';' { '&' } else { last })
                }),
        }
    });
    let mut plain = plain.into_owned();
    // `https%3A%2F%2F` is a whole link inside another one, sometimes twice.
    for _ in 0..2 {
        if !plain.bytes().take(8).any(|byte| byte == b'%') {
            break;
        }
        // What follows belongs to the outer link.
        let end = plain.find('&').unwrap_or(plain.len());
        plain = percent_decode(&plain[..end]);
    }
    plain
}

/// Decodes the characters that shape a link, and leaves the others coded.
fn percent_decode(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        plain.push_str(before);
        let sign = match after.get(..2).map(str::to_ascii_uppercase).as_deref() {
            Some("3A") => ':',
            Some("2F") => '/',
            Some("3F") => '?',
            Some("3D") => '=',
            Some("26") => '&',
            Some("23") => '#',
            Some("25") => '%',
            _ => {
                plain.push('%');
                rest = after;
                continue;
            }
        };
        plain.push(sign);
        rest = &after[2..];
    }
    plain.push_str(rest);
    plain
}

fn decode(text: &str) -> Option<String> {
    let text = text.replace('-', "+").replace('_', "/");
    // Something that isn't part of it can follow.
    let data = (0..4).find_map(|less| {
        let end = text.len().checked_sub(less)?;
        STANDARD_NO_PAD.decode(&text[..end]).ok()
    })?;
    let plain = String::from_utf8(data).ok()?;
    let plain = plain.trim();
    let whole = !plain.contains(|c: char| c.is_whitespace() || c.is_control());
    let link = plain.starts_with("http://") || plain.starts_with("https://");
    (link && whole).then(|| plain.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_in_sentences() {
        for (text, link) in [
            ("See https://a.test/b.zip.", "https://a.test/b.zip"),
            ("(https://a.test/b_(c).zip)", "https://a.test/b_(c).zip"),
            ("<https://a.test/b?c=d&e=f>", "https://a.test/b?c=d&e=f"),
            ("[x](http://a.test/b)", "http://a.test/b"),
            ("[url]http://a.test/b[/url]", "http://a.test/b"),
            ("at www.a.test/b, there", "http://www.a.test/b"),
            ("hxxps://a.test/b", "https://a.test/b"),
            ("HTTP://a.test/B", "http://a.test/B"),
            ("url('http://a.test/b.png')", "http://a.test/b.png"),
            ("url(http://a.test/b.png);c", "http://a.test/b.png"),
            ("http://a.test/?b[]=1&c=2]", "http://a.test/?b[]=1&c=2"),
            ("http://a.test/it's.zip", "http://a.test/it's.zip"),
            ("é→https://a.test/é.zip→", "https://a.test/é.zip→"),
        ] {
            assert_eq!(links(text), [link], "{text}");
        }
        for text in [
            "",
            "http://",
            "www.",
            "awww.a.test",
            "me@www.a.test",
            "a.test",
        ] {
            assert!(links(text).iter().all(|link| link == "http://"), "{text}");
        }
        let three = links("http://a.test/b\nhttp://a.test/c http://a.test/d");
        assert_eq!(three.len(), 3);
        let list = links("http://a.test/b,c;http://a.test/d");
        assert_eq!(list, ["http://a.test/b,c", "http://a.test/d"]);
        assert!(links("http://a.test/a/long...name.zip").is_empty());
    }

    #[test]
    fn finds_links_in_scripts() {
        for (text, link) in [
            (r#""http:\/\/a.test\/b.zip""#, "http://a.test/b.zip"),
            (
                r#"'https:\u002F\u002Fa.test\u002Fb?c=1\u0026d=2'"#,
                "https://a.test/b?c=1&d=2",
            ),
            (r#"http\x3A\x2F\x2Fa.test\x2Fb"#, "http://a.test/b"),
            (r#"{\"u\":\"http://a.test/b\"}"#, "http://a.test/b"),
            (r"http://a.test/b\nmore", "http://a.test/b"),
            ("a='http://a.test/b';", "http://a.test/b"),
            ("`http://a.test/b`", "http://a.test/b"),
            ("http://a.test/?b=1&amp;c=2", "http://a.test/?b=1&c=2"),
            ("u=http%3A%2F%2Fa.test%2Fb%20c&d=1", "http://a.test/b%20c"),
            ("http%253A%252F%252Fa.test%252Fb", "http://a.test/b"),
            ("aHR0cDovL2EudGVzdC9iLnppcA==", "http://a.test/b.zip"),
        ] {
            assert_eq!(links(text), [link], "{text}");
        }
        assert!(links("`http://a.test/${name}.zip`").is_empty());
        assert!(links("aHR0cGFyc2VyIGlzIGEgd29yZA").is_empty());
    }

    #[test]
    fn finds_links_inside_others() {
        for link in [
            "http://a.test/go?to=http%3A%2F%2Fb.test%2Fc.zip&x=1",
            "http://a.test/go?http://b.test/c.zip",
            "http://a.test/save/http://b.test/c.zip",
            "http://a.test/go?u=aHR0cDovL2IudGVzdC9jLnppcA%3D%3D",
        ] {
            assert_eq!(inside(link), ["http://b.test/c.zip"], "{link}");
        }
        assert!(inside("http://a.test/b?c=d").is_empty());
    }

    #[test]
    fn strange_text_is_no_problem() {
        for text in [
            "http://é%",
            "http%3A%2F%2F%",
            "http%3A%2F%2F&",
            r"http:\/\/\",
            r"http://\",
            "https%253A%252F%252F%25",
            "http://\u{1F600}'",
            r"http:\u002F\u002F\uD800",
        ] {
            links(text);
            inside(text);
        }
    }
}
