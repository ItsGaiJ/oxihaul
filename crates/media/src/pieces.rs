//! Videos that a player loads in pieces, without a list of them.
//!
//! The browser sees some of the links. They are either parts of one file, which
//! can be downloaded whole, or files with a number that counts up. Then asking the
//! server shows where the numbers begin and end.

use std::fs;
use std::path::Path;
use std::time::Duration;

use reqwest::header::{CONTENT_RANGE, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RANGE};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::run::{Line, Running};
use crate::{Error, web_link};

/// Longest silence from a server.
const PATIENCE: Duration = Duration::from_secs(10);
/// More pieces than this can't be right: the server answers to every number.
const MOST_PIECES: i64 = 50_000;
/// How much of a piece is enough to see what is in it.
const ENOUGH: u64 = 4 << 20;
/// A file that came at once, and not as a part of something.
const WHOLE: u64 = 1 << 20;
/// How many things to look at, of all that a page loaded.
const MOST_TRACKS: usize = 6;
/// Parts of a file that a link can ask for.
const RANGES: [&str; 11] = [
    "range",
    "bytes",
    "byterange",
    "bytestart",
    "byteend",
    "byte_start",
    "byte_end",
    "startbyte",
    "endbyte",
    "start_byte",
    "end_byte",
];
/// Numbers are counted in millionths, so that fractions stay exact.
const ONE: i64 = 1_000_000;

/// Something that a player loaded while the browser watched.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Stream {
    pub kind: StreamKind,
    /// Some of the links, in the order in which they were loaded.
    pub links: Vec<String>,
    /// How long the file is, or the first piece.
    pub size: Option<u64>,
    /// What the browser told the server.
    pub referer: Option<String>,
    pub origin: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// A list of the pieces, which yt-dlp understands.
    Playlist,
    /// One file, of which the player asked for several parts.
    File,
    /// Files of their own. There may be only one.
    Pieces,
}

impl Stream {
    /// What to tell the server, except for the page.
    pub(crate) fn headers(&self) -> Vec<(String, String)> {
        [("Origin", &self.origin), ("User-Agent", &self.user_agent)]
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value.clone()?)))
            .filter(|(_, value)| HeaderValue::from_str(value).is_ok())
            .collect()
    }
}

/// One file to make from pieces. Stored with the download.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    /// What the recipe calls it.
    pub id: String,
    pub extension: String,
    pub video: bool,
    pub audio: bool,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    File(String),
    Series(Series),
}

/// Links that differ only in numbers that count up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    /// A piece without a number, which the others need before them.
    pub first: Option<String>,
    /// What is around the numbers, so there is one more of these.
    texts: Vec<String>,
    numbers: Vec<Number>,
    count: u32,
}

/// In millionths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Number {
    start: i64,
    step: i64,
    /// Filled up with zeros to this many digits.
    width: usize,
    /// How many digits follow the point. Without this, as few as possible.
    decimals: Option<usize>,
}

impl Number {
    fn show(&self, index: i64) -> String {
        let value = self.start + index * self.step;
        let whole = format!("{:0width$}", value / ONE, width = self.width);
        let rest = format!("{:06}", value % ONE);
        let rest = match self.decimals {
            Some(decimals) => &rest[..decimals.min(6)],
            None => rest.trim_end_matches('0'),
        };
        if rest.is_empty() {
            whole
        } else {
            format!("{whole}.{rest}")
        }
    }
}

impl Series {
    fn link(&self, index: i64) -> String {
        let mut link = self.texts[0].clone();
        for (number, text) in self.numbers.iter().zip(&self.texts[1..]) {
            link += &number.show(index);
            link += text;
        }
        link
    }

    pub fn links(&self) -> impl Iterator<Item = String> + '_ {
        let numbered = (0..i64::from(self.count)).map(|index| self.link(index));
        self.first.clone().into_iter().chain(numbered)
    }

    /// The index of the lowest number that isn't negative.
    fn lowest(&self) -> i64 {
        let steps = self
            .numbers
            .iter()
            .map(|number| number.start / number.step.max(1));
        -steps.min().unwrap_or(0)
    }

    /// The same links with as few digits as possible, if that could be meant too:
    /// `0.2` and `0.4` can lead to `1.0`, or to `1`.
    fn shortened(&self) -> Option<Self> {
        let mut short = self.clone();
        for number in &mut short.numbers {
            number.decimals = number.decimals.filter(|decimals| *decimals == 0);
        }
        (short != *self).then_some(short)
    }

    /// Makes `index` the first one.
    fn begin_at(&mut self, index: i64) {
        for number in &mut self.numbers {
            number.start += index * number.step;
        }
    }
}

/// A piece of a link: text, or digits with what they mean.
#[derive(Clone, Debug, PartialEq)]
struct Token<'a> {
    text: &'a str,
    value: Option<i64>,
    /// Pages put changing values there that mean nothing.
    in_query: bool,
}

impl Token<'_> {
    fn decimals(&self) -> usize {
        self.text.split_once('.').map_or(0, |(_, rest)| rest.len())
    }
}

/// Text and numbers, in turns, beginning with a text.
fn split(link: &str) -> Vec<Token<'_>> {
    let query = link.find('?').unwrap_or(link.len());
    let bytes = link.as_bytes();
    let digits = |from: usize| {
        let rest = &bytes[from.min(bytes.len())..];
        rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
    };
    let (mut tokens, mut text, mut at) = (Vec::new(), 0, 0);
    while at < bytes.len() {
        let mut length = digits(at);
        if length == 0 {
            at += 1;
            continue;
        }
        // In a path, a point comes before the type of the file.
        if at > query && bytes.get(at + length) == Some(&b'.') {
            let rest = digits(at + length + 1);
            if rest > 0 {
                length += 1 + rest;
            }
        }
        let number = &link[at..at + length];
        // Longer ones are names, not numbers.
        let value = (number.split('.').next().unwrap_or_default().len() <= 12)
            .then(|| number.parse::<f64>().ok())
            .flatten()
            .map(|value| (value * ONE as f64).round() as i64);
        for (text, value) in [(&link[text..at], None), (number, value)] {
            tokens.push(Token {
                text,
                value,
                in_query: at > query,
            });
        }
        at += length;
        text = at;
    }
    tokens.push(Token {
        text: &link[text..],
        value: None,
        in_query: text > query,
    });
    tokens
}

/// Links that belong together, as far as they were seen.
#[derive(Debug, PartialEq)]
struct Seen {
    series: Series,
    /// The highest index.
    last: i64,
    /// Which of the links these are.
    members: Vec<usize>,
}

/// A link in parts, and its place among the others.
type Parts<'a> = (usize, Vec<Token<'a>>);

/// Finds what counts up in some links. They can also be from several series, such
/// as one for the picture and one for the sound.
fn find_series(links: &[String]) -> Vec<Seen> {
    let mut left: Vec<Parts> = links.iter().map(|link| split(link)).enumerate().collect();
    let mut found = Vec::new();
    loop {
        let count = |length: usize| left.iter().filter(|(_, one)| one.len() == length).count();
        let Some(length) = left
            .iter()
            .map(|(_, one)| one.len())
            .max_by_key(|one| count(*one))
        else {
            return found;
        };
        let alike = left.iter().filter(|(_, one)| one.len() == length);
        let Some(seen) = solve(alike.cloned().collect()) else {
            return found;
        };
        left.retain(|(number, _)| !seen.members.contains(number));
        found.push(seen);
    }
}

fn solve(parts: Vec<Parts>) -> Option<Seen> {
    let links: Vec<&Vec<Token>> = parts.iter().map(|(_, link)| link).collect();
    let first = *links.first()?;
    let changing: Vec<usize> = (0..first.len())
        .filter(|at| links.iter().any(|link| link[*at].text != first[*at].text))
        .collect();
    let values =
        |at: usize| -> Option<Vec<i64>> { links.iter().map(|link| link[at].value).collect() };
    // A number that only keeps the browser from using an old answer.
    let is_random = |at: usize| {
        let long = links.iter().filter(|link| link[at].decimals() > 6).count();
        2 * long > links.len()
    };
    let counter = changing
        .iter()
        .filter(|at| !is_random(**at))
        .filter_map(|at| {
            let mut sorted = values(*at)?;
            sorted.sort_unstable();
            sorted.dedup();
            let step = sorted.windows(2).map(|two| two[1] - two[0]).min()?;
            let even = sorted.iter().all(|value| (value - sorted[0]) % step == 0);
            // Two alone could be anything.
            let sure = sorted.len() > 2 || step == ONE;
            (even && sure).then_some((sorted.len(), -step, *at, sorted[0]))
        })
        .max();
    let Some((_, step, counter, start)) = counter else {
        return largest_group(&parts, &changing);
    };
    let step = -step;
    let indexes: Vec<i64> = values(counter)?
        .iter()
        .map(|value| (value - start) / step)
        .collect();

    let mut series = Series {
        first: None,
        texts: vec![String::new()],
        numbers: Vec::new(),
        count: 0,
    };
    for at in 0..first.len() {
        let text = first[at].text;
        let number = changing.contains(&at).then(|| values(at)).flatten();
        let number = number.and_then(|values| {
            // The same step between all of them, or it isn't counting.
            let pairs = || values.iter().zip(&indexes);
            let (low, low_at) = pairs().min_by_key(|(_, index)| **index)?;
            let (high, high_at) = pairs().max_by_key(|(_, index)| **index)?;
            let step = (high - low) / (high_at - low_at).max(1);
            let start = low - low_at * step;
            let fits = pairs().all(|(value, index)| *value == start + index * step);
            (fits && step > 0)
                .then(|| describe_number(links.iter().map(|link| &link[at]), start, step))
        });
        match number {
            Some(number) => {
                series.numbers.push(number);
                series.texts.push(String::new());
            }
            // Any value will do.
            None if !changing.contains(&at) || first[at].in_query => {
                if let Some(last) = series.texts.last_mut() {
                    last.push_str(text);
                }
            }
            // Another size of the same video, for example.
            None => return largest_group(&parts, &[at]),
        }
    }
    Some(Seen {
        series,
        last: indexes.into_iter().max()?,
        members: parts.iter().map(|(number, _)| *number).collect(),
    })
}

fn describe_number<'a>(
    seen: impl Iterator<Item = &'a Token<'a>> + Clone,
    start: i64,
    step: i64,
) -> Number {
    let filled = seen
        .clone()
        .filter(|one| one.text.len() > 1 && one.text.starts_with('0') && one.decimals() == 0);
    let mut decimals = seen.map(Token::decimals);
    let first = decimals.next().unwrap_or(0);
    let same = decimals.all(|one| one == first);
    Number {
        start,
        step,
        width: filled.map(|one| one.text.len()).max().unwrap_or(0),
        // Whole numbers so far don't say how a fraction would look.
        decimals: (same && first <= 6 && (first > 0 || step % ONE == 0)).then_some(first),
    }
}

/// Tries again with those links that are the same in one of these places.
fn largest_group(links: &[Parts], places: &[usize]) -> Option<Seen> {
    let alike = |at: usize, text: &str| -> Vec<Parts> {
        let same = links.iter().filter(|(_, link)| link[at].text == text);
        same.cloned().collect()
    };
    let group = places
        .iter()
        .flat_map(|at| links.iter().map(|(_, link)| alike(*at, link[*at].text)))
        .filter(|group| (2..links.len()).contains(&group.len()))
        .max_by_key(Vec::len)?;
    solve(group)
}

/// The same link without the part of the file that it asks for.
fn without_range(link: &str) -> Option<String> {
    let (start, query) = link.split_once('?')?;
    let is_range = |pair: &&str| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        RANGES.contains(&name.to_ascii_lowercase().as_str())
            && value.starts_with(|c: char| c.is_ascii_digit())
            && value.chars().all(|c| c.is_ascii_digit() || c == '-')
    };
    let kept: Vec<&str> = query.split('&').filter(|pair| !is_range(pair)).collect();
    let changed = kept.len() < query.split('&').count();
    changed.then(|| match kept.is_empty() {
        true => start.to_owned(),
        false => format!("{start}?{}", kept.join("&")),
    })
}

/// What the first bytes of a piece say about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// Can be the beginning of a file of this type.
    Begins(&'static str),
    /// Needs another piece before it.
    Follows(&'static str),
}

fn shape(data: &[u8]) -> Option<Shape> {
    let kind = data.get(4..8).unwrap_or_default();
    match kind {
        b"ftyp" | b"moov" => return Some(Shape::Begins("mp4")),
        b"styp" | b"moof" | b"sidx" | b"emsg" | b"prft" => return Some(Shape::Follows("mp4")),
        _ => {}
    }
    match data {
        [0x1A, 0x45, 0xDF, 0xA3, ..] => Some(Shape::Begins("webm")),
        [0x1F, 0x43, 0xB6, 0x75, ..] => Some(Shape::Follows("webm")),
        [0x47, ..] if data.get(188).is_none_or(|byte| *byte == 0x47) => Some(Shape::Begins("ts")),
        // Both can have a note with the time before them.
        [b'I', b'D', b'3', ..] | [0xFF, 0xF0..=0xF1 | 0xF8..=0xF9, ..] => {
            Some(Shape::Begins("aac"))
        }
        [0xFF, 0xE2..=0xFF, ..] => Some(Shape::Begins("mp3")),
        [b'O', b'g', b'g', b'S', ..] => Some(Shape::Begins("ogg")),
        _ => None,
    }
}

/// An answer from the server.
struct Piece {
    data: Vec<u8>,
    /// How long all of it is.
    size: Option<u64>,
}

/// Asks the server of one stream.
struct Server<'a> {
    client: &'a Client,
    headers: HeaderMap,
}

impl Server<'_> {
    /// The start of a file, or `None` if there is none.
    async fn get(&self, link: &str, most: u64) -> Result<Option<Piece>, Error> {
        let busy = || Error::Temporary("The server doesn't answer.".into());
        let mut answer = self
            .client
            .get(web_link(link)?)
            .headers(self.headers.clone())
            .header(RANGE, format!("bytes=0-{}", most - 1))
            .send()
            .await
            .map_err(|_| busy())?;
        let status = answer.status();
        if matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) {
            return Err(Error::Temporary("The server is busy.".into()));
        }
        let header = |name| {
            let value: Option<&HeaderValue> = answer.headers().get(name);
            value.and_then(|value| value.to_str().ok()).unwrap_or("")
        };
        let kind = header(CONTENT_TYPE).to_ascii_lowercase();
        // A page that says there's nothing here.
        let is_text = kind.starts_with("text/") || kind.contains("json") || kind.contains("xml");
        if !matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) || is_text {
            return Ok(None);
        }
        let size = if status == StatusCode::PARTIAL_CONTENT {
            let (_, total) = header(CONTENT_RANGE).rsplit_once('/').unwrap_or_default();
            total.parse().ok()
        } else {
            answer.content_length()
        };
        let mut data = Vec::new();
        while (data.len() as u64) < most
            && let Some(more) = answer.chunk().await.map_err(|_| busy())?
        {
            data.extend_from_slice(&more);
        }
        data.truncate(most as usize);
        Ok((!data.is_empty()).then_some(Piece { data, size }))
    }

    async fn has(&self, link: &str) -> Result<bool, Error> {
        Ok(self.get(link, 1).await?.is_some())
    }

    /// The last index that exists, from one that does. `bound` is as far as the
    /// numbers go.
    async fn edge(&self, series: &Series, from: i64, bound: i64) -> Result<i64, Error> {
        let towards = (bound - from).signum();
        let most = (bound - from).abs();
        let (mut good, mut bad) = (0, most + 1);
        let mut next = 1;
        while good < most {
            next = next.min(most);
            if !self.has(&series.link(from + towards * next)).await? {
                bad = next;
                break;
            }
            good = next;
            next *= 2;
        }
        while bad - good > 1 {
            let middle = good + (bad - good) / 2;
            if self.has(&series.link(from + towards * middle)).await? {
                good = middle;
            } else {
                bad = middle;
            }
        }
        Ok(from + towards * good)
    }

    /// Finds all pieces of a series of which some were seen.
    async fn complete(&self, mut series: Series, seen: i64) -> Result<Option<Series>, Error> {
        if !self.has(&series.link(seen)).await? {
            // These links work only once, or only with the browser's cookies.
            return Ok(None);
        }
        let lowest = series.lowest();
        if let Some(short) = series.shortened() {
            // The nearest links on both sides that show the difference.
            let differs = |index: &i64| series.link(*index) != short.link(*index);
            let after = (seen..seen + ONE).find(differs);
            let before = (lowest..0).rev().find(differs);
            for index in after.into_iter().chain(before) {
                if self.has(&short.link(index)).await? {
                    series = short;
                    break;
                }
            }
        }
        let first = if lowest < 0 && !self.has(&series.link(lowest)).await? {
            self.edge(&series, 0, lowest).await?
        } else {
            lowest
        };
        let last = self.edge(&series, seen, first + MOST_PIECES).await?;
        if last >= first + MOST_PIECES {
            return Ok(None);
        }
        series.begin_at(first);
        series.count = (last - first + 1) as u32;
        Ok(Some(series))
    }

    /// The average of a few pieces, for all of them.
    async fn guess_size(&self, series: &Series) -> Result<Option<u64>, Error> {
        let count = i64::from(series.count);
        let mut sum = 0;
        let some = [count / 4, count / 2, count * 3 / 4];
        for index in some {
            let piece = self.get(&series.link(index), 1).await?;
            match piece.and_then(|piece| piece.size) {
                Some(size) => sum += size,
                None => return Ok(None),
            }
        }
        Ok(Some(sum / some.len() as u64 * count as u64))
    }
}

/// A file that was found, with what is in it.
struct Found {
    source: Source,
    extension: &'static str,
    size: Option<u64>,
    exact: bool,
    /// From ffprobe, if it's there.
    details: Value,
}

/// Programs and folders for looking into files.
pub(crate) struct Tools<'a> {
    pub client: &'a Client,
    /// Comes with FFmpeg.
    pub ffprobe: Option<&'a Path>,
    pub folder: &'a Path,
}

/// What yt-dlp would say about a page with these streams, and how to get them.
pub(crate) async fn look(
    streams: &[&Stream],
    title: &str,
    tools: &Tools<'_>,
) -> Result<(Value, Vec<Track>), Error> {
    let mut found = Vec::new();
    for stream in streams {
        let server = Server {
            client: tools.client,
            headers: headers(stream),
        };
        for candidate in candidates(stream) {
            if found.len() == MOST_TRACKS {
                break;
            }
            let one = match candidate {
                Candidate::File(link, part) => look_at_file(&server, &link, part, tools).await,
                Candidate::Series(seen) => look_at_series(&server, seen, streams, tools).await,
            };
            match one {
                Ok(one) => found.extend(one),
                Err(Error::NothingFound) => {}
                Err(error) => return Err(error),
            }
        }
    }
    let seconds = |found: &Found| {
        let text = found.details["format"]["duration"].as_str();
        text.and_then(|text| text.parse::<f64>().ok())
            // That of a series is only the length of its first piece.
            .filter(|_| matches!(found.source, Source::File(_)))
    };
    // What is much shorter is something else, like an advertisement.
    let longest = found.iter().filter_map(seconds).fold(0.0, f64::max);
    found.retain(|one| seconds(one).is_none_or(|length| length > longest * 0.9));

    let (mut formats, mut tracks) = (Vec::new(), Vec::new());
    for (number, one) in found.into_iter().enumerate() {
        let (format, track) = describe(one, format!("p{number}"))?;
        formats.push(format);
        tracks.push(track);
    }
    if tracks.is_empty() {
        return Err(Error::NothingFound);
    }
    let answer = json!({
        "title": title,
        "duration": (longest > 0.0).then_some(longest),
        "formats": formats,
    });
    Ok((answer, tracks))
}

enum Candidate {
    /// A link, and how much of it was seen at once.
    File(String, u64),
    Series(Seen),
}

/// What some links can lead to.
fn candidates(stream: &Stream) -> Vec<Candidate> {
    let Some(link) = stream.links.first() else {
        return Vec::new();
    };
    if stream.kind == StreamKind::File {
        return vec![Candidate::File(link.clone(), 0)];
    }
    if let Some(whole) = without_range(link) {
        return vec![Candidate::File(whole, stream.size.unwrap_or(0))];
    }
    // The player loaded it at once. Short ones are the start of a series.
    if stream.links.len() == 1 && stream.size.is_some_and(|size| size >= WHOLE) {
        return vec![Candidate::File(link.clone(), 0)];
    }
    let found = find_series(&stream.links);
    found.into_iter().map(Candidate::Series).collect()
}

async fn look_at_series(
    server: &Server<'_>,
    seen: Seen,
    all: &[&Stream],
    tools: &Tools<'_>,
) -> Result<Option<Found>, Error> {
    let Some(mut series) = server.complete(seen.series, seen.last).await? else {
        return Ok(None);
    };
    let Some(piece) = server.get(&series.link(0), ENOUGH).await? else {
        return Ok(None);
    };
    let (extension, starts) = match shape(&piece.data) {
        // The starts of several series, and not a series.
        Some(Shape::Begins("mp4")) if !has_contents(&piece.data) => return Ok(None),
        Some(Shape::Begins(extension)) => (extension, vec![(None, Vec::new())]),
        Some(Shape::Follows(extension)) => (
            extension,
            find_starts(server, &series, extension, all).await?,
        ),
        // Scrambled, or not a video at all.
        None => return Ok(None),
    };
    let mut best = None;
    for (link, mut sample) in starts {
        sample.extend_from_slice(&piece.data);
        let Some(program) = tools.ffprobe else {
            best = Some((link, Value::Null));
            break;
        };
        let failed = |error: std::io::Error| Error::Final(error.to_string());
        let folder = tempfile::tempdir_in(tools.folder).map_err(failed)?;
        let name = format!("sample.{extension}");
        fs::write(folder.path().join(&name), sample).map_err(failed)?;
        let input = ["-count_frames", "-protocol_whitelist", "file", "-i", &name];
        let (details, is_clean) = probe(program, folder.path(), &input.map(String::from)).await?;
        // With the start of another series, nothing in it makes sense.
        let plays = details["streams"].as_array().is_some_and(|streams| {
            let frames = |one: &Value| one["nb_read_frames"].as_str() != Some("0");
            !streams.is_empty()
                && streams
                    .iter()
                    .any(|one| frames(one) && one["nb_read_frames"].is_string())
        });
        if plays && (is_clean || best.is_none()) {
            best = Some((link, details));
        }
        if plays && is_clean {
            break;
        }
    }
    let Some((first, details)) = best else {
        return Ok(None);
    };
    series.first = first;
    let size = server.guess_size(&series).await?;
    Ok(Some(Found {
        source: Source::Series(series),
        extension,
        size,
        exact: false,
        details,
    }))
}

/// Whether there is more than the description at the start of an MP4.
fn has_contents(data: &[u8]) -> bool {
    data.windows(4)
        .any(|four| four == b"mdat" || four == b"moof")
}

/// Looks for pieces with the start of a file, which the pieces of a series need.
/// Those with the most similar links come first.
async fn find_starts(
    server: &Server<'_>,
    series: &Series,
    extension: &str,
    all: &[&Stream],
) -> Result<Vec<(Option<String>, Vec<u8>)>, Error> {
    /// Names and numbers.
    fn words(link: &str) -> Vec<&str> {
        let mut words: Vec<&str> = link
            .split(|c: char| !c.is_ascii_alphanumeric())
            .flat_map(|word| [word, word.trim_start_matches(|c: char| !c.is_ascii_digit())])
            .filter(|word| !word.is_empty())
            .collect();
        words.sort_unstable();
        words.dedup();
        words
    }
    // What is the same in all pieces.
    let own = series.texts.join("/");
    let (folder, own_words) = (series.texts[0].as_str(), words(&own));
    let similar = |link: &str| {
        let same = |(a, b): &(u8, u8)| a == b;
        let start = link.bytes().zip(folder.bytes()).take_while(same).count();
        let folders = link[..start].matches('/').count();
        let shared = words(link)
            .iter()
            .filter(|word| own_words.contains(word))
            .count();
        (folders, shared, start)
    };
    let pieces = all
        .iter()
        .filter(|stream| stream.kind == StreamKind::Pieces);
    let mut links: Vec<&str> = pieces
        .flat_map(|stream| stream.links.iter().map(String::as_str))
        .filter(|link| !series.links().any(|own| own == **link))
        .collect();
    links.sort_by_key(|link| std::cmp::Reverse(similar(link)));
    let mut starts = Vec::new();
    for link in links.into_iter().take(2 * MOST_TRACKS) {
        let Some(piece) = server.get(link, ENOUGH).await? else {
            continue;
        };
        let begins = match shape(&piece.data) {
            Some(Shape::Begins(kind)) => kind == extension,
            _ => false,
        };
        if begins && !(extension == "mp4" && has_contents(&piece.data)) {
            starts.push((Some(link.to_owned()), piece.data));
        }
    }
    Ok(starts)
}

/// A file that is there as a whole, and longer than the `part` that was seen.
async fn look_at_file(
    server: &Server<'_>,
    link: &str,
    part: u64,
    tools: &Tools<'_>,
) -> Result<Option<Found>, Error> {
    let Some(piece) = server.get(link, 4096).await? else {
        return Ok(None);
    };
    let Some(Shape::Begins(extension)) = shape(&piece.data) else {
        return Ok(None);
    };
    if piece.size.is_some_and(|size| size <= part) {
        return Ok(None);
    }
    let url = web_link(link)?;
    let details = match tools.ffprobe {
        Some(program) => {
            let lines = server.headers.iter().filter_map(|(name, value)| {
                Some(format!("{}: {}\r\n", name.as_str(), value.to_str().ok()?))
            });
            let input = [
                // A file that leads to others can't make it read those of the user.
                "-protocol_whitelist",
                "http,https,tcp,tls",
                "-rw_timeout",
                "10000000",
                "-headers",
                &lines.collect::<String>(),
                "-i",
                url.as_str(),
            ];
            probe(program, tools.folder, &input.map(String::from))
                .await?
                .0
        }
        None => Value::Null,
    };
    Ok(Some(Found {
        source: Source::File(link.to_owned()),
        extension,
        size: piece.size,
        exact: piece.size.is_some(),
        details,
    }))
}

fn headers(stream: &Stream) -> HeaderMap {
    let referer = stream.referer.clone().map(|page| ("Referer".into(), page));
    stream
        .headers()
        .into_iter()
        .chain(referer)
        .filter_map(|(name, value)| {
            let name: HeaderName = name.parse().ok()?;
            Some((name, value.parse().ok()?))
        })
        .collect()
}

/// Asks ffprobe what is in a file, and whether all of it is as it should be.
/// Nothing if it can't tell.
async fn probe(program: &Path, folder: &Path, input: &[String]) -> Result<(Value, bool), Error> {
    let mut arguments = [
        "-v",
        "error",
        "-of",
        "json",
        "-show_streams",
        "-show_format",
    ]
    .map(String::from)
    .to_vec();
    arguments.extend_from_slice(input);
    let mut running = Running::start(program, folder, &arguments)?;
    let (mut answer, mut is_clean) = (String::new(), true);
    while let Some(line) = running.next().await {
        match line {
            Line::Out(line) => answer += &line,
            Line::Err(_) => is_clean = false,
        }
    }
    running.ended().await?;
    Ok((serde_json::from_str(&answer).unwrap_or_default(), is_clean))
}

/// A format as yt-dlp would describe it, and how to get it.
fn describe(found: Found, id: String) -> Result<(Value, Track), Error> {
    let none = Vec::new();
    let streams = found.details["streams"].as_array().unwrap_or(&none);
    let of = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind);
    let (video, audio) = (of("video"), of("audio"));
    let is_locked = |stream: &Value| {
        let tag = stream["codec_tag_string"].as_str();
        matches!(tag, Some("encv" | "enca"))
    };
    if streams.iter().any(is_locked) {
        return Err(Error::Protected);
    }
    let codec = |stream: Option<&Value>| match stream.and_then(|one| one["codec_name"].as_str()) {
        // The names that yt-dlp has for them.
        Some("h264") => json!("avc1"),
        Some("aac") => json!("mp4a.40.2"),
        Some(name) => json!(name),
        None if streams.is_empty() => Value::Null,
        None => json!("none"),
    };
    let number = |value: &Value| value.as_str().and_then(|text| text.parse::<f64>().ok());
    let rate = |stream: Option<&Value>| Some(number(&stream?["bit_rate"])? / 1000.0);
    let frames = video.and_then(|stream| {
        let (frames, seconds) = stream["avg_frame_rate"].as_str()?.split_once('/')?;
        let (frames, seconds) = (frames.parse::<f64>().ok()?, seconds.parse::<f64>().ok()?);
        (seconds > 0.0).then_some(frames / seconds)
    });
    let is_sound = video.is_none() && audio.is_some();
    let extension = match found.extension {
        "mp4" if is_sound => "m4a",
        "ts" if is_sound => "aac",
        other => other,
    };
    let (protocol, size) = match found.source {
        Source::File(_) => ("https", "filesize"),
        Source::Series(_) => ("http_dash_segments", "filesize_approx"),
    };
    let format = json!({
        "format_id": id,
        "ext": extension,
        "vcodec": codec(video),
        "acodec": codec(audio),
        "width": video.map(|stream| &stream["width"]),
        "height": video.map(|stream| &stream["height"]),
        "fps": frames,
        "tbr": rate(video).or_else(|| rate(audio)),
        "abr": rate(audio),
        "protocol": protocol,
        if found.exact { "filesize" } else { size }: found.size,
    });
    let track = Track {
        id,
        extension: extension.into(),
        video: video.is_some() || streams.is_empty(),
        audio: audio.is_some() || streams.is_empty(),
        source: found.source,
    };
    Ok((format, track))
}

/// The file that tells yt-dlp what to download.
pub(crate) fn info(
    tracks: &[Track],
    page: &str,
    referer: Option<&str>,
    headers: &[(String, String)],
) -> Value {
    let mut told: serde_json::Map<String, Value> = headers
        .iter()
        .map(|(name, value)| (name.clone(), json!(value)))
        .collect();
    if let Some(referer) = referer {
        told.insert("Referer".into(), json!(referer));
    }
    let formats: Vec<Value> = tracks
        .iter()
        .map(|track| {
            let codec = |has: bool| if has { Value::Null } else { json!("none") };
            let mut format = json!({
                "format_id": track.id,
                "ext": track.extension,
                "vcodec": codec(track.video),
                "acodec": codec(track.audio),
                "http_headers": told,
            });
            match &track.source {
                Source::File(link) => {
                    format["url"] = json!(link);
                    format["protocol"] = json!("https");
                }
                Source::Series(series) => {
                    let pieces = series.links().map(|link| json!({"url": link}));
                    format["url"] = json!(page);
                    format["protocol"] = json!("http_dash_segments");
                    format["fragments"] = pieces.collect();
                }
            }
            format
        })
        .collect();
    json!({
        "id": "video",
        "title": "video",
        "extractor": "generic",
        "extractor_key": "Generic",
        "webpage_url": page,
        "formats": formats,
    })
}

/// A client for finding out which pieces there are.
pub(crate) fn client() -> Result<Client, Error> {
    Client::builder()
        .connect_timeout(PATIENCE)
        .read_timeout(PATIENCE)
        .referer(false)
        .http1_only()
        .build()
        .map_err(|error| Error::Final(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The links from `first` on, and how far the numbers were seen.
    fn series(links: &[&str]) -> Option<(Vec<String>, i64)> {
        let links: Vec<String> = links.iter().map(|link| (*link).to_owned()).collect();
        let seen = find_series(&links).into_iter().next()?;
        let links = (0..4).map(|index| seen.series.link(index));
        Some((links.collect(), seen.last))
    }

    #[test]
    fn finds_what_counts_up() {
        let (links, seen) = series(&[
            "https://a.test/v2/1080/seg-9.ts?k=5f3",
            "https://a.test/v2/1080/seg-10.ts?k=5f3",
            "https://a.test/v2/1080/seg-12.ts?k=5f3",
        ])
        .unwrap();
        assert_eq!(links[0], "https://a.test/v2/1080/seg-9.ts?k=5f3");
        assert_eq!(links[2], "https://a.test/v2/1080/seg-11.ts?k=5f3");
        assert_eq!(seen, 3);
        let (links, _) = series(&["https://a.test/008.ts", "https://a.test/009.ts"]).unwrap();
        assert_eq!(links[2], "https://a.test/010.ts");
        // A point in a path isn't part of a number.
        let (links, _) = series(&["http://a.test/720.9.ts", "http://a.test/720.10.ts"]).unwrap();
        assert_eq!(links[3], "http://a.test/720.12.ts");
    }

    #[test]
    fn counts_in_fractions() {
        let (links, _) = series(&[
            "https://a.test/get?t=0.2&v=7",
            "https://a.test/get?t=0.4&v=7",
            "https://a.test/get?t=0.6000000000000001&v=7",
            "https://a.test/get?t=1&v=7",
        ])
        .unwrap();
        assert_eq!(links[2], "https://a.test/get?t=0.6&v=7");
        let (links, _) = series(&[
            "http://a.test/?t=0.50",
            "http://a.test/?t=1.00",
            "http://a.test/?t=1.50",
        ])
        .unwrap();
        assert_eq!(links[3], "http://a.test/?t=2.00");
    }

    #[test]
    fn understands_several_numbers() {
        // Two that count together, and one that means nothing.
        let (links, _) = series(&[
            "https://a.test/3.m4s?from=20&r=0.83475983475",
            "https://a.test/4.m4s?from=30&r=0.12093812093",
            "https://a.test/5.m4s?from=40&r=0.55512093811",
        ])
        .unwrap();
        assert_eq!(links[3], "https://a.test/6.m4s?from=50&r=0.83475983475");
        // The player changed to another size on the way.
        let (links, seen) = series(&[
            "https://a.test/360/1.ts",
            "https://a.test/1080/2.ts",
            "https://a.test/1080/3.ts",
            "https://a.test/1080/4.ts",
        ])
        .unwrap();
        assert_eq!((links[0].as_str(), seen), ("https://a.test/1080/2.ts", 2));
    }

    #[test]
    fn tells_picture_and_sound_apart() {
        let links = [
            "https://a.test/start-0.mp4",
            "https://a.test/start-1.mp4",
            "https://a.test/p0-001.m4s",
            "https://a.test/p1-001.m4s",
            "https://a.test/p0-002.m4s",
            "https://a.test/p1-002.m4s",
            "https://a.test/p0-003.m4s",
        ];
        let found = find_series(&links.map(String::from));
        let mut members: Vec<_> = found.into_iter().map(|seen| seen.members).collect();
        members.sort();
        assert_eq!(members, [vec![0, 1], vec![2, 4, 6], vec![3, 5]]);
    }

    #[test]
    fn leaves_other_links_alone() {
        assert_eq!(series(&["https://a.test/1.ts"]), None);
        assert_eq!(
            series(&["https://a.test/1.ts", "https://a.test/80.ts"]),
            None
        );
        assert_eq!(
            series(&["https://a.test/a/1.ts", "https://a.test/b.ts"]),
            None
        );
        assert_eq!(series(&[]), None);
    }

    #[test]
    fn asks_for_the_whole_file() {
        let whole = |link| without_range(link);
        let link = "https://a.test/v.mp4?a=1&bytestart=0&byteend=99&b=2";
        assert_eq!(whole(link).unwrap(), "https://a.test/v.mp4?a=1&b=2");
        assert_eq!(
            whole("http://a.test/v?range=0-99").unwrap(),
            "http://a.test/v"
        );
        assert_eq!(whole("http://a.test/v?range=all&a=1"), None);
        assert_eq!(whole("http://a.test/v"), None);
    }

    #[test]
    fn knows_the_start_of_a_file() {
        assert_eq!(shape(b"\0\0\0\x18ftypmp42"), Some(Shape::Begins("mp4")));
        assert_eq!(shape(b"\0\0\0\x18moof"), Some(Shape::Follows("mp4")));
        assert_eq!(shape(b"\x47\x40"), Some(Shape::Begins("ts")));
        assert_eq!(shape(b"<html>"), None);
        assert_eq!(shape(b""), None);
    }
}
