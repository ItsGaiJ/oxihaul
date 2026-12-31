//! Translates the text that is made in Rust. The windows use the same file.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The code of each language, and its name for people who speak it. The first
/// one is what the code is written in.
pub const LANGUAGES: [(&str, &str); 2] = [("en", "English"), ("fr", "Français")];

/// Index into [`LANGUAGES`].
static CHOSEN: AtomicUsize = AtomicUsize::new(0);

static FRENCH: LazyLock<HashMap<String, String>> =
    LazyLock::new(|| read(include_str!("../lang/fr/LC_MESSAGES/oxihaul-app.po")));

/// Switches to a language, or to the system's one. Unknown ones become English.
pub fn choose(code: Option<&str>) {
    let system = code.is_none().then(oxihaul_platform::language).flatten();
    let code = code.or(system.as_deref());
    let index = LANGUAGES
        .iter()
        .position(|(known, _)| Some(*known) == code)
        .unwrap_or(0);
    CHOSEN.store(index, Ordering::Relaxed);
}

/// Index into [`LANGUAGES`].
pub fn chosen() -> usize {
    CHOSEN.load(Ordering::Relaxed)
}

fn find(text: &str) -> Option<&'static str> {
    match LANGUAGES[chosen()].0 {
        "fr" => FRENCH.get(text).map(String::as_str),
        _ => None,
    }
}

/// The text in the chosen language, or as it is.
pub fn tr(text: &str) -> String {
    find(text).unwrap_or(text).to_owned()
}

/// Like [`tr`], with a value for each `{}`.
pub fn fill(text: &str, values: &[&str]) -> String {
    put(find(text).unwrap_or(text), values)
}

fn put(text: &str, values: &[&str]) -> String {
    let mut parts = text.split("{}");
    let mut whole = parts.next().unwrap_or_default().to_owned();
    for (index, part) in parts.enumerate() {
        whole.push_str(values.get(index).copied().unwrap_or_default());
        whole.push_str(part);
    }
    whole
}

/// Translates a finished sentence, such as a message from the engine. Parts of
/// it can vary, and stand as `{}` in the list of translations.
pub fn sentence(text: &str) -> String {
    if let Some(known) = find(text) {
        return known.to_owned();
    }
    if LANGUAGES[chosen()].0 != "fr" {
        return text.to_owned();
    }
    FRENCH
        .iter()
        .filter_map(|(pattern, translation)| {
            Some((pattern.len(), translation, matches(pattern, text)?))
        })
        // The longest one says the most about it.
        .max_by_key(|(length, _, _)| *length)
        .map_or_else(
            || text.to_owned(),
            |(_, translation, values)| {
                let values: Vec<String> = values.into_iter().map(sentence).collect();
                let values: Vec<&str> = values.iter().map(String::as_str).collect();
                put(translation, &values)
            },
        )
}

/// What stands for each `{}` of a pattern in a text, if it fits. Only for
/// patterns with enough text of their own.
fn matches<'a>(pattern: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = pattern.split("{}");
    let mut rest = text.strip_prefix(parts.next()?)?;
    let parts: Vec<&str> = parts.collect();
    let (last, middle) = parts.split_last()?;
    if pattern.len() < 12 {
        return None;
    }
    let mut values = Vec::new();
    for part in middle {
        let (value, after) = rest.split_once(part)?;
        values.push(value);
        rest = after;
    }
    values.push(rest.strip_suffix(last)?);
    Some(values)
}

/// Reads a `.po` file. Plural forms and texts over several lines don't occur.
fn read(file: &str) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let mut original = String::new();
    for line in file.lines() {
        let quoted = |start: &str| {
            let text = line.strip_prefix(start)?.trim();
            Some(plain(text.strip_prefix('"')?.strip_suffix('"')?))
        };
        if let Some(text) = quoted("msgid ") {
            original = text;
        } else if let Some(text) = quoted("msgstr ")
            && !original.is_empty()
            && !text.is_empty()
        {
            found.insert(std::mem::take(&mut original), text);
        }
    }
    found
}

fn plain(text: &str) -> String {
    text.replace("\\n", "\n")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use super::*;

    /// Every text between the quotes after `start`.
    fn texts(code: &str, start: &str, found: &mut BTreeSet<String>) {
        for (at, _) in code.match_indices(start) {
            let before = code[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let rest = code[at + start.len()..].trim_start();
            let Some(rest) = rest.strip_prefix('"') else {
                continue;
            };
            let mut escaped = false;
            let end = rest.find(|c| {
                let ends = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            });
            found.insert(plain(&rest[..end.unwrap()]));
        }
    }

    #[test]
    fn every_text_is_translated() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut used = BTreeSet::new();
        for (folder, starts) in [
            (folder.join("ui"), &["tr("] as &[_]),
            (folder.join("src"), &["tr(", "fill("]),
            (folder.join("src/ui"), &["tr(", "fill("]),
        ] {
            for file in fs::read_dir(folder).unwrap() {
                let path = file.unwrap().path();
                if path.is_dir() {
                    continue;
                }
                let code = fs::read_to_string(&path).unwrap();
                // Not the texts of the tests.
                let code = code.split("#[cfg(test)]").next().unwrap();
                for start in starts {
                    texts(code, start, &mut used);
                }
            }
        }
        assert!(used.len() > 100, "the check found almost no texts");
        let missing: Vec<_> = used
            .iter()
            .filter(|text| !FRENCH.contains_key(*text))
            .collect();
        assert!(missing.is_empty(), "without a translation: {missing:#?}");
        for (text, translation) in &*FRENCH {
            assert_eq!(
                text.matches("{}").count(),
                translation.matches("{}").count(),
                "{text}"
            );
        }
    }

    #[test]
    fn patterns_find_what_varies() {
        assert_eq!(
            matches("The answer is {}.", "The answer is 4."),
            Some(vec!["4"])
        );
        assert_eq!(
            matches("From {} to {} here", "From a to b here"),
            Some(vec!["a", "b"])
        );
        assert_eq!(matches("The answer is {}.", "The answer was 4."), None);
        assert_eq!(matches("{} left", "nothing left"), None, "it's too short");
        assert_eq!(matches("The whole text", "The whole text"), None);
    }

    #[test]
    fn reads_translations() {
        let file = "msgid \"\"\nmsgstr \"\"\n\"Language: fr\\n\"\n\n\
                    msgid \"a \\\"b\\\"\"\nmsgstr \"c\\\\d\"\n\nmsgid \"e\"\nmsgstr \"\"\n";
        let found = read(file);
        assert_eq!(found.len(), 1);
        assert_eq!(found["a \"b\""], "c\\d");
        assert_eq!(put("{} of {}", &["1", "2"]), "1 of 2");
    }
}
