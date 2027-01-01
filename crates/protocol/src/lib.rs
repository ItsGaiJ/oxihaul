//! Message types shared by the app, the bridge and the command line.
//!
//! A message is JSON with its length in front, as 32 bits in the computer's own
//! byte order. Firefox uses the same format.

use std::fmt;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Longest message that is accepted.
const LONGEST: usize = 1024 * 1024;

/// Raise this when older programs would misunderstand a message.
pub const VERSION: u32 = 2;

/// The name under which Firefox finds the bridge.
pub const BRIDGE: &str = "oxihaul";

/// The only extension that Firefox lets talk to the bridge.
pub const EXTENSION: &str = "oxihaul@itsgaij";

/// What other programs can ask the running app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Open the main window, or bring it to the front.
    Show,
    /// Close the main window. Downloads continue.
    Close,
    PauseAll,
    ResumeAll,
    /// Pause everything and end the app.
    Quit,
    /// End the app, and go on with its downloads when it starts again.
    Suspend,
    /// Which version of these messages the app understands.
    Hello,
    /// The same, but without starting the app for it.
    Knock,
    /// Whether downloads from a site stay with the browser, or a change of that.
    Site(SiteChoice),
    /// Take over a download from the browser.
    AddDownload(BrowserDownload),
    /// What can be downloaded from a page with a video.
    ListFormats(VideoPage),
    /// Download one of them, by its `id`.
    StartMedia {
        page: VideoPage,
        choice: String,
    },
    /// Show where the user can get the programs for video.
    SetUpVideo,
    /// Show the files on a page.
    ScanPage(PageScan),
    /// Show the files on the page behind a link, or the file that it leads to.
    ScanLink(LinkScan),
}

impl Request {
    /// Whether the browser may ask for this. The rest is for Oxihaul's own
    /// programs.
    pub fn is_for_browsers(&self) -> bool {
        matches!(
            self,
            Self::Show
                | Self::Hello
                | Self::Knock
                | Self::Site(_)
                | Self::AddDownload(_)
                | Self::ListFormats(_)
                | Self::StartMedia { .. }
                | Self::SetUpVideo
                | Self::ScanPage(_)
                | Self::ScanLink(_)
        )
    }
}

/// A download that the browser has started, and leaves to the app if it can take
/// it. Everything in here comes from outside.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserDownload {
    pub url: String,
    /// The page the link was on, as far as the browser tells the server.
    pub page_url: Option<String>,
    /// As in the header that the browser sent.
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    /// The name the page wants, if the server doesn't give one.
    pub file_name: Option<String>,
    /// What the server said about the file, as in the header. It often has the
    /// name.
    pub disposition: Option<String>,
    /// How many bytes the server promised the browser.
    pub size: Option<u64>,
    /// The page that the browser shows. Only for the rules: no server hears
    /// about it.
    pub shown_url: Option<String>,
    /// Someone asked for exactly this file, so the rules don't count.
    #[serde(default)]
    pub chosen: bool,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for BrowserDownload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BrowserDownload")
    }
}

/// What someone wants for the site of a page.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteChoice {
    pub url: String,
    /// Whether its downloads stay with the browser. Without this, it's only a
    /// question.
    pub left: Option<bool>,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for SiteChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SiteChoice")
    }
}

/// Where a video is. Everything in here comes from outside.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPage {
    /// The page or the frame with the video.
    pub url: String,
    /// The page around that frame.
    pub referer: Option<String>,
    /// The video's own link, if it is a file.
    pub media_url: Option<String>,
    /// What its player loaded, if it isn't.
    #[serde(default)]
    pub streams: Vec<VideoStream>,
    /// The title of the tab.
    #[serde(default)]
    pub title: Option<String>,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for VideoPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VideoPage")
    }
}

/// Something that a video player loaded. Everything in here comes from outside.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStream {
    pub kind: StreamKind,
    /// Some of the links, in the order in which they were loaded.
    pub links: Vec<String>,
    /// How long the file is, or the first piece.
    pub size: Option<u64>,
    /// As in the headers that the browser sent.
    pub referer: Option<String>,
    pub origin: Option<String>,
    pub user_agent: Option<String>,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for VideoStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VideoStream")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    /// A list of the pieces.
    Playlist,
    /// One file, of which the player asked for several parts.
    File,
    /// Files of their own.
    Pieces,
}

/// The links on a page, or a part of them: one message can't hold very many.
/// Everything in here comes from outside.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageScan {
    /// The same in every part of one list.
    pub id: String,
    pub url: String,
    pub title: String,
    pub user_agent: Option<String>,
    /// Those for the page's own site.
    pub cookies: Option<String>,
    pub links: Vec<PageLink>,
    /// Whether this is the last part.
    pub last: bool,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for PageScan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PageScan")
    }
}

/// A link that someone wants to look behind. Everything in here comes from outside.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkScan {
    pub url: String,
    /// The page with the link.
    pub page_url: Option<String>,
    pub user_agent: Option<String>,
    /// Those for the site of the link.
    pub cookies: Option<String>,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for LinkScan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LinkScan")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLink {
    /// A whole link, or a piece of text with one if `place` is `Text`.
    pub url: String,
    pub place: LinkPlace,
    /// The name that the page wants for the file.
    pub name: Option<String>,
}

/// Nothing in it may end up in a log.
impl fmt::Debug for PageLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PageLink")
    }
}

/// Where a page has a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPlace {
    Text,
    Link,
    Image,
    Video,
    Audio,
    Asset,
}

/// One line of the menu under a video.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Format {
    pub id: String,
    pub kind: FormatKind,
    /// As in `1080p`.
    pub height: Option<u32>,
    /// Frames per second, if there are more than usual.
    pub frames: Option<u32>,
    pub extension: String,
    pub size: Option<u64>,
    /// Whether `size` is only an estimate.
    pub about: bool,
    /// Kilobits per second.
    pub bitrate: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatKind {
    Video,
    /// The original sound.
    Audio,
    /// The sound, converted.
    Mp3,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    /// For a download from the browser: the app has it, so the browser can stop.
    Done,
    Formats {
        formats: Vec<Format>,
    },
    /// The user has to get the programs for video first.
    NeedsHelpers,
    /// They are being downloaded.
    Getting {
        percent: u32,
    },
    Hello {
        version: u32,
    },
    /// The app isn't running, and nobody asked to start it.
    Asleep,
    /// The site that a rule is for, and whether its downloads stay with the
    /// browser.
    Site {
        site: String,
        left: bool,
    },
    /// The app is about to end, so it no longer does anything else.
    Quitting,
    Failed {
        message: String,
    },
}

pub fn write(stream: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec(message)?;
    if text.len() > LONGEST {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut data = (text.len() as u32).to_ne_bytes().to_vec();
    data.extend(text);
    stream.write_all(&data)?;
    stream.flush()
}

pub fn read<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_ne_bytes(length) as usize;
    if length > LONGEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = vec![0; length];
    stream.read_exact(&mut text)?;
    // By itself, a text that stops too early would look like a closed line.
    serde_json::from_slice(&text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_arrive_as_they_were_sent() {
        let mut line = Vec::new();
        let failed = Answer::Failed {
            message: "é \"quoted\"".into(),
        };
        write(&mut line, &Request::PauseAll).unwrap();
        write(&mut line, &failed).unwrap();
        assert!(line[4..].starts_with(b"{\"type\":\"pause_all\"}"));
        let mut line = line.as_slice();
        assert_eq!(read::<Request>(&mut line).unwrap(), Request::PauseAll);
        assert_eq!(read::<Answer>(&mut line).unwrap(), failed);
        assert!(read::<Answer>(&mut line).is_err(), "nothing is left");
    }

    #[test]
    fn reads_what_the_extension_sends() {
        let read = |text: &str| serde_json::from_str::<Request>(text).unwrap();
        let request = read(
            r#"{"type":"add_download","url":"https://a.test/b","cookies":"c=5ecret","size":7}"#,
        );
        assert!(request.is_for_browsers());
        assert!(!format!("{request:?}").contains("5ecret"));
        let Request::AddDownload(download) = request else {
            panic!("{request:?}");
        };
        assert_eq!(download.url, "https://a.test/b");
        assert_eq!(download.cookies.as_deref(), Some("c=5ecret"));
        assert_eq!((download.size, download.page_url), (Some(7), None));
        assert!(!download.chosen && download.shown_url.is_none());
        for text in ["show", "hello", "knock"] {
            assert!(read(&format!("{{\"type\":\"{text}\"}}")).is_for_browsers());
        }
        let site = read(r#"{"type":"site","url":"https://a.test/5ecret"}"#);
        assert!(matches!(&site, Request::Site(site) if site.left.is_none()));
        let page = r#"{"url":"https://a.test/5ecret"}"#;
        let list = read(&format!(
            "{{\"type\":\"list_formats\",{}",
            page.trim_start_matches('{')
        ));
        assert!(matches!(&list, Request::ListFormats(page) if page.referer.is_none()));
        let start = read(&format!(
            "{{\"type\":\"start_media\",\"page\":{page},\"choice\":\"mp3\"}}"
        ));
        let set_up = read(r#"{"type":"set_up_video"}"#);
        let scan = read(
            r#"{"type":"scan_page","id":"1","url":"https://a.test/5ecret","title":"5ecret",
                "cookies":"c=5ecret","last":true,"links":[
                {"url":"https://a.test/5ecret","place":"image"},
                {"url":"'http://a.test/5ecret'","place":"text","name":"5ecret"}]}"#,
        );
        let Request::ScanPage(part) = &scan else {
            panic!("{scan:?}");
        };
        assert_eq!(part.links[0].place, LinkPlace::Image);
        assert!(!format!("{part:?} {:?}", part.links).contains("5ecret"));
        let link = read(r#"{"type":"scan_link","url":"https://a.test/5ecret"}"#);
        for request in [list, start, set_up, scan, link, site] {
            assert!(request.is_for_browsers());
            assert!(!format!("{request:?}").contains("5ecret"));
        }
        assert!(!read(r#"{"type":"quit"}"#).is_for_browsers());
    }

    #[test]
    fn refuses_nonsense() {
        let huge = u32::MAX.to_ne_bytes();
        assert!(read::<Request>(&mut huge.as_slice()).is_err());
        let empty = read::<Request>(&mut [0; 4].as_slice()).unwrap_err();
        assert_eq!(empty.kind(), io::ErrorKind::InvalidData);
        let mut unknown = 14u32.to_ne_bytes().to_vec();
        unknown.extend(b"{\"type\":\"fly\"}");
        assert!(read::<Request>(&mut unknown.as_slice()).is_err());
    }
}
