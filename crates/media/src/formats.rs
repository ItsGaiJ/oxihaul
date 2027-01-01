//! Turns what yt-dlp says about a page into a short menu.
//!
//! Sites offer dozens of formats. Only the best one of each size and file type
//! is worth showing.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::pieces::Track;

/// Longest title in a file name, so that paths stay short enough for Windows.
const LONGEST_TITLE: usize = 120;

/// What a page has to offer.
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub title: String,
    /// The link that worked: the page, or the video on it.
    pub link: String,
    pub referer: Option<String>,
    pub choices: Vec<Choice>,
}

impl Listing {
    pub fn choice(&self, id: &str) -> Option<&Choice> {
        self.choices.iter().find(|choice| choice.id == id)
    }

    /// Not checked for characters that files can't have, except for slashes.
    pub fn file_name(&self, choice: &Choice) -> String {
        let title: String = self
            .title
            .chars()
            .map(|c| if matches!(c, '/' | '\\') { '_' } else { c })
            .take(LONGEST_TITLE)
            .collect();
        format!("{}.{}", title.trim(), choice.extension)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Video,
    /// The sound as the site has it.
    Audio,
    /// The sound as an MP3.
    Mp3,
}

/// One line of the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub kind: Kind,
    /// The shorter side, as in `1080p`. Not every site says.
    pub height: Option<u32>,
    /// Only if it is higher than usual.
    pub frames: Option<u32>,
    pub extension: String,
    pub size: Option<u64>,
    /// Whether `size` is only an estimate.
    pub about: bool,
    /// Kilobits per second, for audio.
    pub bitrate: Option<u32>,
    pub recipe: Recipe,
}

/// How to make a file. Stored with the download, so it can continue later.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    /// yt-dlp's names for the formats, joined by `+`.
    pub formats: String,
    pub then: Then,
    pub extension: String,
    /// How much there is to download, if known.
    pub size: Option<u64>,
    /// What else to tell the server, as the browser did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Where the formats are, if yt-dlp can't find them by itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<Track>,
}

/// What happens to the formats once they are downloaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Then {
    Nothing,
    /// Join video and audio.
    Join,
    /// Put the same audio into another kind of file.
    Repack,
    /// Take the audio out of a video.
    Extract,
    Mp3,
}

/// A part of a format string that yt-dlp would read as something else can't
/// come from yt-dlp itself.
fn is_plain(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || ",/+[]()\"'".contains(c))
}

const AUDIO_TYPES: [&str; 11] = [
    "m4a", "mp3", "opus", "ogg", "oga", "weba", "aac", "flac", "wav", "mka", "alac",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec<'a> {
    None,
    /// Not every site says.
    Unknown,
    Known(&'a str),
}

impl<'a> Codec<'a> {
    fn read(value: &'a Value) -> Self {
        match value.as_str() {
            Some("none") => Self::None,
            Some(name) if !name.is_empty() => Self::Known(name),
            _ => Self::Unknown,
        }
    }

    fn starts_with(self, names: &[&str]) -> bool {
        matches!(self, Self::Known(codec) if names.iter().any(|name| codec.starts_with(name)))
    }
}

#[derive(Clone, Debug)]
struct Format<'a> {
    id: &'a str,
    extension: &'a str,
    video: Codec<'a>,
    audio: Codec<'a>,
    height: Option<u32>,
    frames: f64,
    size: Option<u64>,
    about: bool,
    bitrate: f64,
    audio_bitrate: f64,
    /// One plain file, not a list of small pieces.
    direct: bool,
    /// Has the same colours on every screen.
    plain_colours: bool,
    language: i64,
    quality: f64,
    /// Quiet parts are made louder.
    levelled: bool,
}

impl<'a> Format<'a> {
    fn read(value: &'a Value, duration: Option<f64>) -> Option<Self> {
        let text = |name: &str| value[name].as_str().unwrap_or_default();
        let number = |name: &str| value[name].as_f64().filter(|number| number.is_finite());
        let whole = |name: &str| number(name).filter(|n| *n >= 1.0).map(|n| n as u64);
        let id = value["format_id"].as_str().filter(|id| is_plain(id))?;
        let extension = value["ext"].as_str()?;
        let good = (1..6).contains(&extension.len())
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());
        if !good || extension == "mhtml" {
            return None;
        }
        let height = whole("height");
        let height = match (height, whole("width")) {
            (Some(height), Some(width)) => Some(height.min(width)),
            (height, _) => height,
        };
        let mut video = Codec::read(&value["vcodec"]);
        let mut audio = Codec::read(&value["acodec"]);
        if video == Codec::Unknown
            && height.is_none()
            && (AUDIO_TYPES.contains(&extension) || value["height"].as_f64() == Some(0.0))
        {
            video = Codec::None;
            // Then this can't be missing.
            if audio == Codec::None {
                audio = Codec::Unknown;
            }
        }
        let bitrate = number("tbr").unwrap_or(0.0);
        let exact = whole("filesize");
        let size = exact
            .or_else(|| whole("filesize_approx"))
            .or_else(|| duration.map(|seconds| (bitrate * 125.0 * seconds) as u64))
            .filter(|size| *size > 0);
        Some(Self {
            id,
            extension,
            video,
            audio,
            height: height.and_then(|height| u32::try_from(height).ok()),
            frames: number("fps").unwrap_or(0.0),
            size,
            about: exact.is_none(),
            bitrate,
            audio_bitrate: number("abr").unwrap_or(0.0),
            direct: matches!(text("protocol"), "https" | "http"),
            plain_colours: matches!(text("dynamic_range"), "" | "SDR"),
            language: value["language_preference"].as_i64().unwrap_or(-1),
            quality: number("quality").unwrap_or(0.0),
            levelled: id.ends_with("-drc") || text("format_note").contains("DRC"),
        })
    }

    fn is_video(&self) -> bool {
        self.video != Codec::None
    }

    fn is_audio_only(&self) -> bool {
        self.video == Codec::None && self.audio != Codec::None
    }

    /// Higher is better, among audio of the same type.
    fn audio_rank(&self) -> impl PartialOrd + use<'a> {
        (
            self.language,
            !self.levelled,
            self.audio != Codec::Unknown,
            // Many players know only the usual ones.
            !self.audio.starts_with(&["ac-3", "ec-3", "dts"]),
            self.direct,
            self.quality,
            self.audio_bitrate.max(self.bitrate),
        )
    }

    /// Higher is better, among videos of the same size and type.
    fn video_rank(&self) -> impl PartialOrd + use<'a> {
        let codec = match self.extension {
            // Plays everywhere.
            "mp4" if self.video.starts_with(&["avc", "h264"]) => 3,
            "mp4" if self.video == Codec::Unknown => 2,
            _ => 1,
        };
        (
            self.plain_colours,
            self.direct,
            self.frames.round() as u32,
            codec,
            self.language,
            self.bitrate,
        )
    }

    /// What the audio is called in a file of its own, if yt-dlp takes it out of
    /// a video without changing it.
    fn audio_type(&self) -> Option<&'static str> {
        let Codec::Known(codec) = self.audio else {
            // Nearly always the case for a video without more details.
            return (self.audio == Codec::Unknown).then_some("m4a");
        };
        [
            ("mp4a.40", "m4a"),
            ("aac", "m4a"),
            ("opus", "opus"),
            ("vorbis", "ogg"),
            ("mp3", "mp3"),
            ("flac", "flac"),
        ]
        .into_iter()
        .find_map(|(name, extension)| codec.starts_with(name).then_some(extension))
    }
}

fn best<'a, 'b, R: PartialOrd>(
    formats: impl IntoIterator<Item = &'b Format<'a>>,
    rank: impl Fn(&Format<'a>) -> R,
) -> Option<&'b Format<'a>>
where
    'a: 'b,
{
    formats
        .into_iter()
        .reduce(|best, next| if rank(next) > rank(best) { next } else { best })
}

/// Reads yt-dlp's answer. Without FFmpeg, only files that need no more work can
/// be chosen.
pub fn read(answer: &Value, link: &str, ffmpeg: bool) -> Result<Listing, Error> {
    // A page with several videos is a list. The first one counts.
    let info = match answer["entries"].as_array() {
        Some(entries) => entries
            .iter()
            .find(|entry| entry["formats"].is_array())
            .ok_or(Error::NothingFound)?,
        None => answer,
    };
    if info["is_live"].as_bool() == Some(true) {
        return Err(Error::Live);
    }
    let duration = info["duration"].as_f64().filter(|seconds| *seconds > 0.0);
    let all = info["formats"].as_array().ok_or(Error::NothingFound)?;
    let is_protected = |format: &&Value| format["has_drm"].as_bool() == Some(true);
    let formats: Vec<Format> = all
        .iter()
        .filter(|format| !is_protected(format))
        .filter_map(|format| Format::read(format, duration))
        .collect();

    let mut choices = videos(&formats, ffmpeg);
    choices.extend(audio(&formats, duration, ffmpeg));
    if choices.is_empty() {
        return Err(if all.iter().any(|format| is_protected(&format)) {
            Error::Protected
        } else {
            Error::NothingFound
        });
    }
    let title = info["title"].as_str().unwrap_or_default().trim();
    Ok(Listing {
        title: if title.is_empty() { "video" } else { title }.into(),
        link: link.into(),
        referer: None,
        choices,
    })
}

fn videos(formats: &[Format], ffmpeg: bool) -> Vec<Choice> {
    let sound = |extension: &[&str]| {
        let fitting = formats
            .iter()
            .filter(|format| format.is_audio_only() && extension.contains(&format.extension));
        best(fitting, Format::audio_rank)
    };
    let any_sound = best(
        formats.iter().filter(|format| format.is_audio_only()),
        Format::audio_rank,
    );

    let mut found: BTreeMap<_, (&Format, Option<&Format>)> = BTreeMap::new();
    for format in formats.iter().filter(|format| format.is_video()) {
        let audio = match (format.audio, any_sound) {
            (Codec::None, Some(any)) if ffmpeg => {
                let same_type = match format.extension {
                    "mp4" => sound(&["m4a", "mp4", "aac"]),
                    "webm" => sound(&["webm", "weba", "opus"]),
                    _ => None,
                };
                Some(same_type.unwrap_or(any))
            }
            // A video without its sound isn't what anyone expects.
            (Codec::None, Some(_)) => continue,
            _ => None,
        };
        let extension = match (format.extension, audio) {
            // The same video, in a file that more players know.
            ("ts", None) if ffmpeg => "mp4",
            (own, None) => own,
            ("mp4", Some(audio)) if ["m4a", "mp4", "aac"].contains(&audio.extension) => "mp4",
            ("webm", Some(audio)) if ["webm", "weba", "opus"].contains(&audio.extension) => "webm",
            // Takes any mix.
            _ => "mkv",
        };
        let place = match extension {
            "mp4" => 0,
            "webm" => 1,
            _ => 2,
        };
        let key = (Reverse(format.height.unwrap_or(0)), place, extension);
        let better = found
            .get(&key)
            .is_none_or(|(old, _)| format.video_rank() > old.video_rank());
        if better {
            found.insert(key, (format, audio));
        }
    }

    found
        .into_iter()
        .map(|((_, _, extension), (video, audio))| {
            let size = match audio {
                Some(audio) => video.size.zip(audio.size).map(|(a, b)| a.saturating_add(b)),
                None => video.size,
            };
            let formats = match audio {
                Some(audio) => format!("{}+{}", video.id, audio.id),
                None => video.id.to_owned(),
            };
            let frames = video.frames.round() as u32;
            Choice {
                id: format!("video-{}-{extension}", video.height.unwrap_or(0)),
                kind: Kind::Video,
                height: video.height,
                frames: (31..1000).contains(&frames).then_some(frames),
                extension: extension.into(),
                size,
                about: video.about || audio.is_some_and(|audio| audio.about),
                bitrate: None,
                recipe: Recipe {
                    formats,
                    then: match audio {
                        Some(_) => Then::Join,
                        None if extension != video.extension => Then::Repack,
                        None => Then::Nothing,
                    },
                    extension: extension.into(),
                    size,
                    headers: Vec::new(),
                    tracks: Vec::new(),
                },
            }
        })
        .collect()
}

fn audio(formats: &[Format], duration: Option<f64>, ffmpeg: bool) -> Vec<Choice> {
    let make = |format: &Format, kind, extension: &str, then| {
        let kilobits = Some(format.audio_bitrate)
            .filter(|rate| *rate > 0.0)
            .or_else(|| Some(format.bitrate).filter(|rate| *rate > 0.0 && !format.is_video()));
        // A video is much larger than the audio in it.
        let whole = matches!(then, Then::Nothing | Then::Repack);
        let guess = || {
            let (rate, seconds) = (kilobits.filter(|_| then == Then::Extract)?, duration?);
            Some((rate * 125.0 * seconds) as u64)
        };
        let size = if whole { format.size } else { guess() };
        Choice {
            id: match kind {
                Kind::Mp3 => "mp3".into(),
                _ => format!("audio-{extension}"),
            },
            kind,
            height: None,
            frames: None,
            extension: extension.into(),
            size,
            about: format.about || !whole,
            bitrate: kilobits
                .filter(|_| kind == Kind::Audio)
                .map(|rate| rate.round() as u32),
            recipe: Recipe {
                formats: format.id.into(),
                then,
                extension: extension.into(),
                size: format.size,
                headers: Vec::new(),
                tracks: Vec::new(),
            },
        }
    };

    let mut found: Vec<(&Format, &str, Then)> = Vec::new();
    for format in formats.iter().filter(|format| format.is_audio_only()) {
        let (extension, then) = match format.extension {
            "webm" | "weba" if ffmpeg && format.audio.starts_with(&["opus"]) => {
                ("opus", Then::Repack)
            }
            "webm" | "weba" if ffmpeg && format.audio.starts_with(&["vorbis"]) => {
                ("ogg", Then::Repack)
            }
            // An audio file in a video's clothes.
            "mp4" if ffmpeg && format.audio.starts_with(&["mp4a.40"]) => ("m4a", Then::Repack),
            // Without its codec, there may be better words for the same.
            "mp4" | "webm" if format.audio == Codec::Unknown => continue,
            own => (own, Then::Nothing),
        };
        match found.iter_mut().find(|(_, other, _)| *other == extension) {
            Some(old) => {
                if format.audio_rank() > old.0.audio_rank() {
                    *old = (format, extension, then);
                }
            }
            None => found.push((format, extension, then)),
        }
    }
    // Other languages can come in other types. Keep to the original one.
    let language = found.iter().map(|(format, ..)| format.language).max();
    found.retain(|(format, ..)| Some(format.language) == language);

    let mut source = best(found.iter().map(|(format, ..)| *format), Format::audio_rank);
    let mut choices: Vec<Choice> = found
        .iter()
        .map(|(format, extension, then)| make(format, Kind::Audio, extension, *then))
        .collect();
    choices.sort_by_key(|choice| (Reverse(choice.bitrate), choice.extension.clone()));
    if choices.is_empty() && ffmpeg {
        // The sound is usually the same in every size, so a small video will do.
        let with_sound = || {
            formats
                .iter()
                .filter(|format| format.is_video() && format.audio != Codec::None)
        };
        let rank = |format: &Format| {
            let height = format.height.unwrap_or(0);
            let small = height <= 720;
            let nearest = if small {
                i64::from(height)
            } else {
                -i64::from(height)
            };
            (
                format.language,
                format.audio_bitrate,
                small,
                nearest,
                format.direct,
            )
        };
        source = best(with_sound(), rank);
        let whole = with_sound().filter(|format| format.audio_type().is_some());
        if let Some(format) = best(whole, rank) {
            let extension = format.audio_type().unwrap_or("m4a");
            choices.push(make(format, Kind::Audio, extension, Then::Extract));
        }
    }
    let has_mp3 = choices.iter().any(|choice| choice.extension == "mp3");
    if let Some(format) = source.filter(|_| ffmpeg && !has_mp3) {
        choices.push(make(format, Kind::Mp3, "mp3", Then::Mp3));
    }
    choices
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn labels(listing: &Listing) -> Vec<(&str, &str, Then)> {
        listing
            .choices
            .iter()
            .map(|one| {
                (
                    one.id.as_str(),
                    one.recipe.formats.as_str(),
                    one.recipe.then,
                )
            })
            .collect()
    }

    /// Like the answer for a video on YouTube.
    fn large_site() -> Value {
        json!({"title": " A/B: test ", "duration": 100, "formats": [
            {"format_id": "sb0", "ext": "mhtml", "vcodec": "none", "acodec": "none"},
            {"format_id": "233", "ext": "mp4", "vcodec": "none", "protocol": "m3u8_native"},
            {"format_id": "140-drc", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2",
             "abr": 130, "quality": 3, "filesize": 1_000_100, "protocol": "https"},
            {"format_id": "139", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.5",
             "abr": 48, "quality": 2, "filesize": 400_000, "protocol": "https"},
            {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2",
             "abr": 129.5, "quality": 3, "filesize": 1_000_000, "protocol": "https",
             "language_preference": 10},
            {"format_id": "140-fr", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2",
             "abr": 160, "quality": 3, "filesize": 1_000_000, "protocol": "https"},
            {"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus",
             "abr": 128, "quality": 3, "filesize": 900_000, "protocol": "https",
             "language_preference": 10},
            {"format_id": "312", "ext": "mp4", "vcodec": "avc1.64002A", "acodec": "none",
             "width": 1920, "height": 1080, "fps": 60, "tbr": 7000, "protocol": "m3u8_native"},
            {"format_id": "299", "ext": "mp4", "vcodec": "avc1.64002A", "acodec": "none",
             "width": 1920, "height": 1080, "fps": 60, "tbr": 3500, "filesize": 30_000_000,
             "protocol": "https", "dynamic_range": "SDR"},
            {"format_id": "399", "ext": "mp4", "vcodec": "av01.0.09M.08", "acodec": "none",
             "width": 1920, "height": 1080, "fps": 60, "tbr": 1700, "filesize": 15_000_000,
             "protocol": "https"},
            {"format_id": "699", "ext": "mp4", "vcodec": "av01.0.09M.10", "acodec": "none",
             "width": 1920, "height": 1080, "fps": 60, "tbr": 9000, "filesize": 16_000_000,
             "protocol": "https", "dynamic_range": "HDR10"},
            {"format_id": "303", "ext": "webm", "vcodec": "vp9", "acodec": "none",
             "width": 1920, "height": 1080, "fps": 60, "tbr": 3200, "filesize": 28_000_000,
             "protocol": "https"},
            {"format_id": "18", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2",
             "width": 360, "height": 640, "fps": 30, "tbr": 400, "protocol": "https"},
            {"format_id": "9", "ext": "mp4", "vcodec": "avc1", "height": 4320, "has_drm": true},
            {"format_id": "a+b", "ext": "mp4", "height": 4320},
        ]})
    }

    #[test]
    fn shows_the_best_of_each_size_and_type() {
        let listing = read(&large_site(), "https://a.com/", true).unwrap();
        assert_eq!(
            labels(&listing),
            [
                ("video-1080-mp4", "299+140", Then::Join),
                ("video-1080-webm", "303+251", Then::Join),
                ("video-360-mp4", "18", Then::Nothing),
                ("audio-m4a", "140", Then::Nothing),
                ("audio-opus", "251", Then::Repack),
                ("mp3", "140", Then::Mp3),
            ]
        );
        let [first, _, small, sound, ..] = &listing.choices[..] else {
            panic!("choices are missing");
        };
        assert_eq!((first.size, first.about), (Some(31_000_000), false));
        assert_eq!(first.frames, Some(60));
        // Worked out from the bitrate.
        assert_eq!((small.size, small.about), (Some(5_000_000), true));
        assert_eq!(small.frames, None);
        assert_eq!(sound.bitrate, Some(130));
        assert_eq!(listing.file_name(first), "A_B: test.mp4");
        assert_eq!(listing.choice("mp3").unwrap().size, None);
        assert_eq!(listing.choice("video-1-mp4"), None);
    }

    #[test]
    fn without_ffmpeg_only_whole_files_are_shown() {
        let listing = read(&large_site(), "https://a.com/", false).unwrap();
        assert_eq!(
            labels(&listing),
            [
                ("video-360-mp4", "18", Then::Nothing),
                ("audio-m4a", "140", Then::Nothing),
                ("audio-webm", "251", Then::Nothing),
            ]
        );
    }

    /// PeerTube and many small sites say nothing about codecs.
    #[test]
    fn works_without_details() {
        let answer = json!({"title": "", "formats": [
            {"format_id": "240p", "ext": "mp4", "height": 240, "filesize": 10},
            {"format_id": "720p", "ext": "mp4", "height": 720, "filesize": 30},
            {"format_id": "1080p", "ext": "mp4", "height": 1080, "filesize": 40},
        ]});
        let listing = read(&answer, "https://a.com/", true).unwrap();
        assert_eq!(
            labels(&listing),
            [
                ("video-1080-mp4", "1080p", Then::Nothing),
                ("video-720-mp4", "720p", Then::Nothing),
                ("video-240-mp4", "240p", Then::Nothing),
                ("audio-m4a", "720p", Then::Extract),
                ("mp3", "720p", Then::Mp3),
            ]
        );
        assert_eq!(listing.title, "video");
        assert_eq!(
            listing.choices[3].size, None,
            "a video's size isn't the audio's"
        );
    }

    #[test]
    fn mixed_types_go_into_mkv() {
        let answer = json!({"title": "a", "formats": [
            {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720},
            {"format_id": "a", "ext": "webm", "vcodec": "none", "acodec": "opus"},
        ]});
        let listing = read(&answer, "https://a.com/", true).unwrap();
        assert_eq!(listing.choices[0].id, "video-720-mkv");
        // A video that never had sound needs no joining.
        let answer = json!({"title": "a", "formats": [
            {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720},
        ]});
        let listing = read(&answer, "https://a.com/", true).unwrap();
        assert_eq!(labels(&listing), [("video-720-mp4", "v", Then::Nothing)]);
    }

    #[test]
    fn protected_and_live_videos_are_refused() {
        let protected = json!({"formats": [
            {"format_id": "a", "ext": "mp4", "height": 720, "has_drm": true},
        ]});
        let read = |answer: Value| read(&answer, "https://a.com/", true).unwrap_err();
        assert_eq!(read(protected), Error::Protected);
        assert_eq!(read(json!({"formats": []})), Error::NothingFound);
        assert_eq!(read(json!({"entries": []})), Error::NothingFound);
        assert_eq!(read(json!([])), Error::NothingFound);
        assert_eq!(
            read(json!({"is_live": true, "formats": [{"format_id": "a", "ext": "mp4"}]})),
            Error::Live
        );
    }
}
