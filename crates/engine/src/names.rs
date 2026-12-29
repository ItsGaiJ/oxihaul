//! File names that are safe on every system, so files can be copied between
//! computers.

use std::collections::HashSet;
use std::io;
use std::path::Path;

use percent_encoding::percent_decode;

/// Leaves room for " (123)" and ".part" within the usual limit of 255.
const MAX_BYTES: usize = 200;

const FALLBACK: &str = "download";

/// Turns any text into a safe file name.
pub fn sanitize(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_direction_mark(*c))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    // Windows drops dots and spaces at the end.
    let clean = clean.trim_start().trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return FALLBACK.into();
    }
    let clean = if is_reserved(clean) {
        format!("_{clean}")
    } else {
        clean.into()
    };
    shorten(&clean)
}

/// These can make `exe.txt` look like something else.
fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut rest = match stem.strip_prefix("COM").or(stem.strip_prefix("LPT")) {
        Some(rest) => rest.chars(),
        None => return false,
    };
    matches!(rest.next(), Some('0'..='9' | '¹' | '²' | '³')) && rest.next().is_none()
}

fn shorten(name: &str) -> String {
    if name.len() <= MAX_BYTES {
        return name.into();
    }
    let (stem, extension) = split_extension(name);
    let mut end = MAX_BYTES - extension.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = stem[..end].trim_end_matches(['.', ' ']);
    format!("{stem}{extension}")
}

/// Splits before the extension, keeping pairs like `.tar.gz` together.
fn split_extension(name: &str) -> (&str, &str) {
    let find = |text: &str| {
        text.rfind('.')
            .filter(|&dot| dot > 0 && text.len() - dot <= 16)
    };
    let Some(dot) = find(name) else {
        return (name, "");
    };
    let at = match find(&name[..dot]) {
        Some(inner) if name[inner..dot].eq_ignore_ascii_case(".tar") => inner,
        _ => dot,
    };
    name.split_at(at)
}

/// The name with ` (1)`, ` (2)` and so on. Zero gives the name itself.
pub fn numbered(name: &str, number: u32) -> String {
    if number == 0 {
        return name.into();
    }
    let (stem, extension) = split_extension(name);
    format!("{stem} ({number}){extension}")
}

/// Compares names the way Windows and macOS do.
pub fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// All names in a folder, folded for comparing. A missing folder is empty.
pub fn taken_in(folder: &Path) -> io::Result<HashSet<String>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    entries
        .map(|entry| Ok(fold(&entry?.file_name().to_string_lossy())))
        .collect()
}

/// The first numbered name that is free, both for itself and its `.part` file.
pub fn unique(name: &str, taken: &HashSet<String>) -> String {
    (0..)
        .map(|number| numbered(name, number))
        .find(|name| {
            let folded = fold(name);
            !taken.contains(&folded) && !taken.contains(&format!("{folded}.part"))
        })
        .expect("there is always a next number")
}

/// Picks a name from what the server said, or else from the link.
pub fn from_response(content_disposition: Option<&[u8]>, link: &reqwest::Url) -> String {
    if let Some(name) = content_disposition.and_then(from_disposition) {
        return sanitize(&name);
    }
    let last = link
        .path_segments()
        .and_then(|mut parts| parts.rfind(|part| !part.is_empty()))
        .unwrap_or_default();
    // Decoding can produce slashes, which sanitize() removes.
    sanitize(&percent_decode(last.as_bytes()).decode_utf8_lossy())
}

/// Reads the name in a `Content-Disposition` header. `filename*` wins.
fn from_disposition(header: &[u8]) -> Option<String> {
    let mut plain = None;
    for (key, value) in parameters(header) {
        if key.eq_ignore_ascii_case("filename*") {
            if let Some(name) = decode_extended(&value) {
                return Some(name);
            }
        } else if key.eq_ignore_ascii_case("filename") && plain.is_none() {
            // Not standard, but many servers percent-encode this one too.
            let text = match String::from_utf8(value) {
                Ok(text) => percent_decode(text.as_bytes())
                    .decode_utf8()
                    .map_or(text.clone(), Into::into),
                Err(error) => latin1(error.as_bytes()),
            };
            plain = Some(text).filter(|text| !text.trim().is_empty());
        }
    }
    plain
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// Decodes `UTF-8''na%C3%AFve.txt`.
fn decode_extended(value: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(value).ok()?;
    let mut parts = value.splitn(3, '\'');
    let (charset, _language, text) = (parts.next()?, parts.next()?, parts.next()?);
    let bytes: Vec<u8> = percent_decode(text.as_bytes()).collect();
    let name = if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()?
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        latin1(&bytes)
    } else {
        return None;
    };
    Some(name).filter(|name| !name.trim().is_empty())
}

/// Splits `attachment; a=b; c="d;e"` into its named values.
fn parameters(header: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut rest = header.iter().copied().peekable();
    // Skip the "attachment" part, unless the header starts with a value.
    let mut key = Vec::new();
    while let Some(byte) = rest.next() {
        match byte {
            b';' => key.clear(),
            b'=' => {
                while rest.next_if(u8::is_ascii_whitespace).is_some() {}
                let mut value = Vec::new();
                if rest.next_if_eq(&b'"').is_some() {
                    while let Some(byte) = rest.next() {
                        match byte {
                            b'"' => break,
                            // Only quotes and backslashes are really escaped;
                            // some servers send plain Windows paths.
                            b'\\' => match rest.next_if(|b| matches!(b, b'"' | b'\\')) {
                                Some(escaped) => value.push(escaped),
                                None => value.push(b'\\'),
                            },
                            byte => value.push(byte),
                        }
                    }
                } else {
                    while let Some(byte) = rest.next_if(|&b| b != b';') {
                        value.push(byte);
                    }
                    value = value.trim_ascii().to_vec();
                }
                let name = String::from_utf8_lossy(key.trim_ascii()).into_owned();
                found.push((name, value));
                key.clear();
            }
            byte => key.push(byte),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_what_windows_rejects() {
        assert_eq!(sanitize("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize("tab\there\u{0}.txt"), "tabhere.txt");
        assert_eq!(sanitize("name. . ."), "name");
        assert_eq!(sanitize("photo\u{202E}gpj.exe"), "photogpj.exe");
    }

    #[test]
    fn never_leaves_the_folder() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize(r"..\..\boot.ini"), "boot.ini");
        assert_eq!(sanitize(r"C:\Windows\a.dll"), "a.dll");
        for name in ["..", ".", "", "/", "   ", "a/.."] {
            assert_eq!(sanitize(name), "download", "{name:?}");
        }
    }

    #[test]
    fn avoids_reserved_names() {
        for name in [
            "CON",
            "nul.txt",
            "Com1.tar.gz",
            "LPT9",
            "aux .c",
            "COM¹",
            "conin$",
        ] {
            assert_eq!(sanitize(name), format!("_{name}"));
        }
        for name in ["CONSOLE", "COM10", "COM", "nullable.txt", "comb"] {
            assert_eq!(sanitize(name), name);
        }
    }

    #[test]
    fn shortens_but_keeps_the_extension() {
        let name = sanitize(&format!("{}.tar.gz", "é".repeat(300)));
        assert!(name.len() <= MAX_BYTES);
        assert!(name.ends_with("é.tar.gz"));
        assert!(sanitize(&"x".repeat(500)).len() <= MAX_BYTES);
    }

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("a.txt", 0), "a.txt");
        assert_eq!(numbered("a.txt", 1), "a (1).txt");
        assert_eq!(numbered("a.tar.gz", 2), "a (2).tar.gz");
        assert_eq!(numbered(".hidden", 1), ".hidden (1)");
        assert_eq!(numbered("read me", 1), "read me (1)");
    }

    #[test]
    fn capitals_do_not_make_a_new_name() {
        let taken: HashSet<_> = ["a.txt", "a (1).txt.part"].map(fold).into();
        assert_eq!(unique("A.TXT", &taken), "A (2).TXT");
        assert_eq!(unique("b.txt", &taken), "b.txt");
    }

    #[test]
    fn reads_content_disposition() {
        let name = |text: &[u8]| from_disposition(text);
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(name(b"attachment; filename=a.zip"), some("a.zip"));
        assert_eq!(
            name(b"attachment;filename=\"a;b \\\"c.zip\""),
            some("a;b \"c.zip")
        );
        assert_eq!(
            name(b"attachment; filename=\"x.zip\"; filename*=UTF-8''na%C3%AFve.zip"),
            some("naïve.zip")
        );
        assert_eq!(
            name("attachment; filename=\"é.zip\"".as_bytes()),
            some("é.zip")
        );
        assert_eq!(name(b"attachment; filename=\"\xE9.zip\""), some("é.zip"));
        assert_eq!(name(b"attachment; filename=\"a%20b.zip\""), some("a b.zip"));
        assert_eq!(
            name(b"attachment; FileName = a.zip ; size=3"),
            some("a.zip")
        );
        assert_eq!(
            name(b"attachment; filename*=UTF-16''x; filename=y"),
            some("y")
        );
        assert_eq!(name(b"attachment"), None);
        assert_eq!(name(b"attachment; filename=\"\""), None);
        assert_eq!(name(b"filename=\"unclosed"), some("unclosed"));
    }

    #[test]
    fn falls_back_to_the_link() {
        let name = |link: &str| from_response(None, &link.parse().unwrap());
        assert_eq!(name("https://a.test/x/b%20c.zip?token=1#y"), "b c.zip");
        assert_eq!(name("https://a.test/x/"), "x");
        assert_eq!(name("https://a.test/"), "download");
        assert_eq!(name("https://a.test/..%2F..%2Fevil.sh"), "evil.sh");
    }
}
