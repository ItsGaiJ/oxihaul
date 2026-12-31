//! Sorts files by the end of their name.

use oxihaul_engine::has_type;
use reqwest::Url;

use crate::Place;

/// What kind of file is behind a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Video,
    Audio,
    Images,
    Archives,
    Documents,
    WebAssets,
    Other,
}

/// `ts` is mostly video on the web, although programmers use it too.
const VIDEO: &str = "mp4 m4v mkv webm avi mov wmv flv f4v mpg mpeg mpe m2ts mts ts 3gp 3g2 ogv ogm \
                     vob divx rm rmvb asf mxf";
const AUDIO: &str = "mp3 m4a m4b aac flac wav ogg oga opus wma aif aiff aifc ape ac3 dts mka mid \
                     midi amr au mp2 ra weba wv";
const IMAGES: &str = "jpg jpeg jpe jfif png apng gif webp avif bmp svg tif tiff ico heic heif jxl \
                      jp2 psd ai eps raw cr2 nef arw dng tga xcf";
const ARCHIVES: &str = "zip zipx 7z rar gz tgz bz2 tbz2 xz txz zst tzst tar lz lzma lz4 cab iso img \
                        dmg pkg jar arj ace lha lzh z cpio";
const DOCUMENTS: &str = "pdf doc docx docm dot dotx xls xlsx xlsm xlsb ppt pptx pptm pps ppsx odt \
                         ods odp odg rtf txt md csv tsv epub mobi azw azw3 djvu fb2 cbz cbr ps tex \
                         xps chm nfo pages numbers key log";
const WEB_ASSETS: &str = "js mjs cjs css scss less map json jsonp xml rss atom woff woff2 ttf otf eot \
                          ttc wasm webmanifest vtt srt";
/// Files of other kinds, so their links aren't taken for pages.
const OTHERS: &str = "exe msi msix appx apk aab ipa deb rpm appimage flatpak snap bin run bat cmd sh \
                      ps1 com scr dll sys torrent m3u8 m3u mpd pls ics vcf db sqlite sql bak dat par2 \
                      sfv md5 sha1 sha256 sha512 sig asc gpg vhd vhdx vmdk ova qcow2 crx xpi stl obj \
                      step dwg dxf blend swf sub ass ssa idx sup nzb patch diff rom cue";

impl Group {
    pub const ALL: [Self; 7] = [
        Self::Video,
        Self::Audio,
        Self::Images,
        Self::Archives,
        Self::Documents,
        Self::WebAssets,
        Self::Other,
    ];

    /// The name counts first: a video in a link is still a video.
    pub(crate) fn of(name: &str, place: Place) -> Self {
        let named = Self::by_name(name);
        if named != Self::Other || has_type(name, OTHERS) {
            return named;
        }
        match place {
            Place::Image => Self::Images,
            Place::Video => Self::Video,
            Place::Audio => Self::Audio,
            Place::Asset => Self::WebAssets,
            Place::Link | Place::Text => Self::Other,
        }
    }

    /// From the end of a file name.
    pub fn by_name(name: &str) -> Self {
        [
            (VIDEO, Self::Video),
            (AUDIO, Self::Audio),
            (IMAGES, Self::Images),
            (ARCHIVES, Self::Archives),
            (DOCUMENTS, Self::Documents),
            (WEB_ASSETS, Self::WebAssets),
        ]
        .into_iter()
        .find(|(types, _)| has_type(name, types))
        .map_or(Self::Other, |(_, group)| group)
    }

    /// From what a server says about a file, such as `video/mp4`.
    pub(crate) fn by_media_type(media_type: &str) -> Self {
        let essence = media_type.split(';').next().unwrap_or_default();
        let essence = essence.trim().to_ascii_lowercase();
        let (class, kind) = essence.split_once('/').unwrap_or_default();
        match (class, kind) {
            ("video", _) => Self::Video,
            ("audio", _) => Self::Audio,
            ("image", _) => Self::Images,
            ("font", _)
            | ("text", "css" | "javascript")
            | ("application", "javascript" | "x-javascript" | "json" | "wasm") => Self::WebAssets,
            (
                "application",
                "zip" | "x-zip-compressed" | "x-7z-compressed" | "vnd.rar" | "x-rar-compressed"
                | "gzip" | "x-gzip" | "x-tar" | "x-xz" | "x-bzip2" | "zstd" | "x-iso9660-image",
            ) => Self::Archives,
            ("application", "pdf" | "rtf" | "msword" | "epub+zip") | ("text", "csv" | "plain") => {
                Self::Documents
            }
            ("application", kind)
                if kind.starts_with("vnd.openxmlformats-officedocument")
                    || kind.starts_with("vnd.oasis.opendocument")
                    || kind.starts_with("vnd.ms-") =>
            {
                Self::Documents
            }
            _ => Self::Other,
        }
    }
}

/// The type at the end of a file name, if it is a known one.
pub(crate) fn kind(name: &str) -> Option<String> {
    let known = Group::by_name(name) != Group::Other || has_type(name, OTHERS) || is_part(name);
    let (_, kind) = name.rsplit_once('.')?;
    known.then(|| kind.to_lowercase())
}

/// Such as `/download/5` or `/attachment.php?id=5`, where only the server knows
/// the name.
pub(crate) fn sounds_like_a_file(url: &Url) -> bool {
    let text = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .any(|word| {
            matches!(
                word.as_str(),
                "dl" | "download" | "downloadfile" | "getfile" | "attachment" | "attachments"
            )
        })
}

/// One part of a large archive, such as `a.r05`, `a.7z.001` or `a.z01`.
fn is_part(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, kind)| {
        let digits = kind.trim_start_matches(|c: char| matches!(c, 'r'..='z' | 'R'..='Z'));
        matches!(kind.len() - digits.len(), 0 | 1)
            && digits.len() == 3 - (kind.len() - digits.len())
            && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// The file name in a link. Some have it at the end: `/get?file=a.zip`.
pub(crate) fn name(url: &Url) -> String {
    let name = oxihaul_engine::file_name(None, url);
    if kind(&name).is_some() {
        return name;
    }
    url.query_pairs()
        .map(|(key, value)| if value.is_empty() { key } else { value })
        .filter(|value| !value.contains("://"))
        .find_map(|value| {
            let last = value.rsplit(['/', '\\']).next()?.trim();
            kind(last).map(|_| oxihaul_engine::safe_name(last))
        })
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_link() {
        for (link, expected) in [
            ("http://a.test/b/c%20d.ZIP?x=1", "c d.ZIP"),
            ("http://a.test/get.php?id=4&file=dir/e.mp3", "e.mp3"),
            ("http://a.test/get?a.7z", "a.7z"),
            ("http://a.test/b.html?next=c", "b.html"),
            ("http://a.test/v1.2/", "v1.2"),
        ] {
            assert_eq!(name(&Url::parse(link).unwrap()), expected, "{link}");
        }
    }

    #[test]
    fn parts_of_archives_are_files() {
        for name in ["a.r00", "a.7z.001", "a.z12", "a.S01"] {
            assert!(kind(name).is_some(), "{name}");
        }
        for name in ["a.rs", "a.12", "a.html", "a", "a.0012", "a.rr1", "r.é1"] {
            assert_eq!(kind(name), None, "{name}");
        }
    }

    #[test]
    fn some_links_only_sound_like_files() {
        for (link, expected) in [
            ("http://a.test/download/5", true),
            ("http://a.test/index.php?action=Attachment&id=5", true),
            ("http://a.test/downloads", false),
            ("http://download.test/", false),
        ] {
            let url = Url::parse(link).unwrap();
            assert_eq!(sounds_like_a_file(&url), expected, "{link}");
        }
    }

    #[test]
    fn the_place_decides_when_the_name_does_not() {
        assert_eq!(Group::of("a.mp4", Place::Link), Group::Video);
        assert_eq!(Group::of("a.mp4", Place::Image), Group::Video);
        assert_eq!(Group::of("show", Place::Image), Group::Images);
        assert_eq!(Group::of("setup.exe", Place::Asset), Group::Other);
        assert_eq!(Group::of("show", Place::Link), Group::Other);
        assert_eq!(Group::of("api", Place::Asset), Group::WebAssets);
    }

    #[test]
    fn servers_know_the_type_too() {
        for (text, group) in [
            ("video/mp4", Group::Video),
            ("Image/PNG; a=b", Group::Images),
            ("application/zip", Group::Archives),
            ("text/html", Group::Other),
            ("application/octet-stream", Group::Other),
            ("", Group::Other),
        ] {
            assert_eq!(Group::by_media_type(text), group, "{text}");
        }
    }
}
