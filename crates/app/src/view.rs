//! Turns downloads into the text the window shows.

use std::path::{Component, Path, PathBuf};

use jiff::{Timestamp, ZonedDateTime};
use oxihaul_engine::{Download, Problem, Progress, State};

use crate::ui::{Action, Row, Tone};
use crate::words::{fill, sentence, tr};

/// What is known about a download, from the database and, if it runs here, from
/// its latest progress.
pub fn row(
    download: &Download,
    progress: Option<&Progress>,
    speed: u64,
    now: &ZonedDateTime,
) -> Row {
    let state = progress.map_or(download.state, |progress| progress.state);
    let problem = match progress {
        Some(progress) => progress.problem,
        None => download.problem,
    };
    let message = match progress {
        Some(progress) => progress.message.as_deref(),
        None => download.message.as_deref(),
    };
    let warning = match progress {
        Some(progress) => progress.warning.as_deref(),
        None => download.warning.as_deref(),
    };
    let received = progress.map_or(download.written, |progress| progress.received);
    let size = progress
        .and_then(|progress| progress.size)
        .or(download.size);
    let name = progress
        .and_then(|progress| progress.file_name.clone())
        .unwrap_or_else(|| download.likely_name());
    let fraction = match size {
        _ if state == State::Done => 1.0,
        Some(size) if size > 0 => received.min(size) as f64 / size as f64,
        _ => 0.0,
    };
    let percent = match size {
        // Never 100% before it's done.
        Some(_) => format!("{}%", ((fraction * 100.0) as u32).min(99)),
        None => bytes(received),
    };

    let status = match state {
        State::Queued if download.waiting => tr("Waiting"),
        State::Queued => tr("Not started"),
        State::Connecting => tr("Connecting"),
        State::Downloading => format!("{percent}  {}/s", bytes(speed)),
        State::Finishing => tr("Finishing"),
        State::Done => bytes(size.unwrap_or(received)),
        State::Paused if problem.is_some() => format!("{percent}  {}", tr("Stopped")),
        State::Paused => format!("{percent}  {}", tr("Paused")),
        State::WaitingToRetry => format!("{percent}  {}", tr("Retrying")),
        State::LinkExpired => tr("Link expired"),
        State::Failed => tr("Failed"),
    };
    let mut detail = Vec::new();
    if state != State::Done {
        match size {
            Some(size) => detail.push(fill("{} of {}", &[&bytes(received), &bytes(size)])),
            None if received > 0 => detail.push(tr("Size not known")),
            None => {}
        }
        if let Some(size) = size
            && state == State::Downloading
            && speed > 0
        {
            let left = size.saturating_sub(received) / speed;
            detail.push(fill("{} left", &[&duration(left)]));
        }
    }
    let mut detail = detail.join(", ");
    for text in [message, warning].into_iter().flatten() {
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(&sentence(text));
    }

    let (what, time) = match download.finished_at {
        Some(time) if state == State::Done => ("Finished {}, {}", time),
        _ => ("Added {}, {}", download.created_at),
    };
    let time =
        Timestamp::from_second(time).map(|time| time.to_zoned_datetime(now.time_zone().clone()));
    let dated = match &time {
        Ok(time) => {
            let day = format!("{} {}", day(time), time.year());
            fill(what, &[&day, &time.strftime("%H:%M").to_string()])
        }
        Err(_) => String::new(),
    };
    let date = match time {
        // Its speed needs the room.
        Ok(time) if !state.is_active() => short_date(&time, now),
        _ => String::new(),
    };

    let tone = match (state, problem) {
        (State::Done, _) => Tone::Ok,
        (State::LinkExpired | State::Failed, _) => Tone::Bad,
        (State::WaitingToRetry, _) | (State::Paused, Some(_)) => Tone::Warn,
        (State::Paused, None) => Tone::Paused,
        (State::Queued, _) => Tone::Off,
        _ => Tone::Busy,
    };
    let action = match state {
        State::Done => Action::None,
        _ if state.is_active() => Action::Pause,
        _ if needs_restart(problem) => Action::Restart,
        _ => Action::Resume,
    };
    Row {
        // SQLite counts up from 1, so this never overflows in practice.
        id: i32::try_from(download.id).unwrap_or(i32::MAX),
        name: name.into(),
        date: date.into(),
        status: status.into(),
        detail: detail.into(),
        folder: if state == State::Done {
            download.folder.display().to_string().into()
        } else {
            "".into()
        },
        dated: dated.into(),
        tone,
        // A finished row needs no bar behind it.
        progress: if state == State::Done {
            0.0
        } else {
            fraction as f32
        },
        action,
        unfinished: state != State::Done,
        waiting: state == State::Queued && download.waiting,
        category: download
            .category
            .and_then(|id| i32::try_from(id).ok())
            .unwrap_or(0),
    }
}

/// Whether going on would only fail again, so starting over is what's left.
pub fn needs_restart(problem: Option<Problem>) -> bool {
    matches!(
        problem,
        Some(Problem::Changed | Problem::Damaged | Problem::Checksum)
    )
}

/// Whether text from the clipboard looks like something to download.
pub fn is_link(text: &str) -> bool {
    let text = text.trim();
    let start = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    (start.starts_with("http://") || start.starts_with("https://"))
        && !text.contains(char::is_whitespace)
}

/// A folder in about `limit` characters: its last names say the most.
pub fn short_path(path: &Path, limit: usize) -> String {
    let full = path.display().to_string();
    if full.chars().count() <= limit {
        return full;
    }
    let is_name = |part: &Component| matches!(part, Component::Normal(_));
    let root: PathBuf = path
        .components()
        .take_while(|part| !is_name(part))
        .collect();
    let names: Vec<_> = path.components().filter(is_name).collect();
    let shorter = (1..names.len()).map(|skipped| {
        let mut short = root.join("…");
        short.extend(&names[skipped..]);
        short.display().to_string()
    });
    let mut last = full;
    for short in shorter {
        last = short;
        if last.chars().count() <= limit {
            break;
        }
    }
    last
}

/// A size the way Windows writes it: 1 KB is 1024 bytes.
pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if value < 1024 {
        return format!("{value} {}", tr("B"));
    }
    let mut size = value as f64 / 1024.0;
    let mut unit = 0;
    // 999.5 would be written as 1000.
    while size >= 999.5 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    // Three digits at most, so the column stays narrow.
    let decimals = usize::from(size < 99.95);
    let number = format!("{size:.decimals$}");
    // The mark before the decimals differs between languages.
    format!("{} {}", number.replace('.', &tr(".")), tr(UNITS[unit]))
}

/// As short as it can be without becoming unclear.
fn short_date(time: &ZonedDateTime, now: &ZonedDateTime) -> String {
    if time.date() == now.date() {
        time.strftime("%H:%M").to_string()
    } else if time.year() == now.year() {
        day(time)
    } else {
        format!("{} {}", day(time), time.year())
    }
}

/// The day and the month.
fn day(time: &ZonedDateTime) -> String {
    let month = match time.month() {
        1 => tr("Jan"),
        2 => tr("Feb"),
        3 => tr("Mar"),
        4 => tr("Apr"),
        5 => tr("May"),
        6 => tr("Jun"),
        7 => tr("Jul"),
        8 => tr("Aug"),
        9 => tr("Sep"),
        10 => tr("Oct"),
        11 => tr("Nov"),
        _ => tr("Dec"),
    };
    format!("{} {month}", time.day())
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{} s", seconds.max(1)),
        60..3600 => format!("{} min", seconds.div_ceil(60)),
        3600..86400 => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
        _ => tr("more than a day"),
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;

    use super::*;

    #[test]
    fn long_folders_keep_their_last_names() {
        let folder = |names: &[&str]| names.iter().collect::<PathBuf>();
        let long = folder(&["home", "someone", "Downloads", "music"]);
        let whole = long.display().to_string();
        assert_eq!(short_path(&long, whole.len()), whole);
        for (limit, names) in [
            (18, &["…", "Downloads", "music"] as &[_]),
            (7, &["…", "music"]),
            // The last name stays, even if it's too long.
            (3, &["…", "music"]),
        ] {
            assert_eq!(
                short_path(&long, limit),
                folder(names).display().to_string()
            );
        }
        assert_eq!(short_path(Path::new("downloads"), 3), "downloads");
    }

    #[test]
    fn dates_are_as_short_as_possible() {
        let at = |year, month, day, hour| {
            let time = date(year, month, day).at(hour, 5, 0, 0);
            time.to_zoned_datetime(TimeZone::UTC).unwrap()
        };
        let now = at(2026, 12, 29, 17);
        for (time, text) in [
            (at(2026, 12, 29, 9), "09:05"),
            (at(2026, 12, 28, 23), "28 Dec"),
            (at(2026, 1, 3, 12), "3 Jan"),
            (at(2025, 12, 29, 17), "29 Dec 2025"),
        ] {
            assert_eq!(short_date(&time, &now), text);
        }
    }

    #[test]
    fn sizes_stay_short() {
        for (value, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1536, "1.5 KB"),
            (102_349, "100 KB"),
            (1023 << 10, "1.0 MB"),
            (150 << 20, "150 MB"),
            (5 << 30, "5.0 GB"),
        ] {
            assert_eq!(bytes(value), text);
        }
    }

    #[test]
    fn times_are_rounded_up() {
        assert_eq!(duration(0), "1 s");
        assert_eq!(duration(61), "2 min");
        assert_eq!(duration(3661), "1 h 1 min");
        assert_eq!(duration(1 << 40), "more than a day");
    }

    #[test]
    fn only_links_are_taken_from_the_clipboard() {
        assert!(is_link(" https://example.com/a.zip\n"));
        assert!(is_link("HTTP://example.com"));
        for text in [
            "",
            "é",
            "httpé€",
            "ftp://a",
            "see https://a.com",
            "https://a.com b",
        ] {
            assert!(!is_link(text), "{text}");
        }
    }
}
