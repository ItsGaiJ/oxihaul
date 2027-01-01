//! Behaves like yt-dlp towards Oxihaul, with the test server as its only site.
//!
//! A page there is the JSON that yt-dlp would print, where each format also has
//! a `url`. More fields make it misbehave: `stand_in_error` is an error to end
//! with, and `stand_in_slow_join` starts another program that never ends.

use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if let [mode, file] = &arguments[..]
        && mode == "--hold"
    {
        // Keeps a file open, like FFmpeg while it works.
        let _file = File::create(file).unwrap();
        sleep(Duration::from_secs(60));
        return;
    }
    if let Err(error) = run(&arguments) {
        eprintln!("ERROR: {error}");
        exit(1);
    }
}

fn run(arguments: &[String]) -> Result<()> {
    let mut line = String::new();
    let given = arguments
        .iter()
        .find_map(|one| one.strip_prefix("--load-info-json="));
    let (options, link) = if given.is_some() {
        (arguments, "")
    } else if arguments.iter().any(|one| one == "--batch-file=-") {
        std::io::stdin().read_line(&mut line)?;
        (arguments, line.trim_end())
    } else {
        let end = arguments.iter().position(|argument| argument == "--");
        let end = end.ok_or("there must be -- before the link")?;
        let [link] = &arguments[end + 1..] else {
            return Err("there must be one link".into());
        };
        (&arguments[..end], link.as_str())
    };
    let has = |name: &str| options.iter().any(|option| option == name);
    let value = |name: &str| {
        options
            .iter()
            .find_map(|option| option.strip_prefix(name)?.strip_prefix('='))
    };
    if !has("--ignore-config") {
        return Err("the user's settings would count".into());
    }

    let mut page = Vec::new();
    if let Some(file) = given {
        page = fs::read(file)?;
    } else {
        let (status, mut body) = get(link, 0)?;
        if status != 200 {
            return Err(
                format!("[a] b: Unable to download webpage: HTTP Error {status}: x").into(),
            );
        }
        body.read_to_end(&mut page)?;
    }
    let Ok(info) = serde_json::from_slice::<Value>(&page) else {
        return Err(format!("Unsupported URL: {link}").into());
    };
    if has("--dump-single-json") {
        if let Some(error) = info["stand_in_error"].as_str() {
            return Err(error.into());
        }
        eprintln!("WARNING: As if something were missing.");
        println!("{info}");
        return Ok(());
    }

    let mut files = Vec::new();
    let formats = value("--format").ok_or("no format")?;
    let limit = value("--limit-rate").and_then(|limit| limit.parse::<u64>().ok());
    for id in formats.split('+') {
        let format = info["formats"]
            .as_array()
            .and_then(|all| all.iter().find(|format| format["format_id"] == id))
            .ok_or("Requested format is not available")?;
        let extension = format["ext"].as_str().unwrap_or("mp4");
        let name = if formats.contains('+') {
            format!("media.f{id}.{extension}")
        } else {
            format!("media.{extension}")
        };
        if let Some(pieces) = format["fragments"].as_array() {
            let mut all = Vec::new();
            for piece in pieces {
                let (status, mut body) = get(piece["url"].as_str().ok_or("no link")?, 0)?;
                if status != 200 {
                    return Err(format!("fragment not found: HTTP Error {status}").into());
                }
                body.read_to_end(&mut all)?;
            }
            fs::write(&name, all)?;
        } else {
            fetch(format["url"].as_str().ok_or("no link")?, &name, limit)?;
        }
        files.push(PathBuf::from(name));
    }
    // As the real one, only complain about the end now.
    if let Some(error) = info["stand_in_late_error"].as_str() {
        return Err(error.into());
    }

    let step = |name: &str| {
        let report = json!({"status": "started", "postprocessor": name});
        println!("oxihaul {report}");
    };
    if info["stand_in_slow_join"].as_bool() == Some(true) {
        step("Merger");
        let hold = ["--hold", "media.temp.mkv"];
        Command::new(env::current_exe()?).args(hold).status()?;
        return Err("the other program ended".into());
    }
    if let Some(extension) = value("--merge-output-format") {
        step("Merger");
        convert(&files, &[], extension)?;
    } else if let Some(extension) = value("--remux-video") {
        step("VideoRemuxer");
        convert(&files, &[], extension)?;
    } else if let Some(kind) = value("--audio-format") {
        step("ExtractAudio");
        match kind {
            "mp3" => convert(&files, b"MP3", "mp3")?,
            _ => convert(
                &files,
                b"SOUND",
                info["stand_in_sound"].as_str().unwrap_or("m4a"),
            )?,
        }
    }
    step("MoveFiles");
    Ok(())
}

/// Puts the files behind each other, so a test can check every byte.
fn convert(files: &[PathBuf], start: &[u8], extension: &str) -> Result<()> {
    let mut all = start.to_vec();
    for file in files {
        all.extend(fs::read(file)?);
    }
    let temporary = Path::new("media.temp.out");
    fs::write(temporary, all)?;
    for file in files {
        fs::remove_file(file)?;
    }
    fs::rename(temporary, format!("media.{extension}"))?;
    Ok(())
}

/// Downloads one file, or the rest of it.
fn fetch(link: &str, name: &str, limit: Option<u64>) -> Result<()> {
    let show = |status: &str, received: u64, size: u64| {
        let report = json!({
            "status": status,
            "filename": name,
            "downloaded_bytes": received,
            "total_bytes": size,
        });
        println!("oxihaul {report}");
        let _ = std::io::stdout().flush();
    };
    if let Ok(done) = fs::metadata(name) {
        show("finished", done.len(), done.len());
        return Ok(());
    }
    let part = format!("{name}.part");
    let mut received = fs::metadata(&part).map_or(0, |file| file.len());
    let (status, mut body) = get(link, received)?;
    if !matches!(status, 200 | 206) {
        return Err(
            format!("unable to download video data: HTTP Error {status}: {link} is busy").into(),
        );
    }
    let size = received + body.left;
    let mut file = File::options().append(true).create(true).open(&part)?;
    let mut buffer = [0; 8192];
    let start = Instant::now();
    let mut now = 0;
    let mut shown = Instant::now();
    loop {
        let length = body.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        file.write_all(&buffer[..length])?;
        received += length as u64;
        now += length as u64;
        if let Some(limit) = limit {
            let due = Duration::from_secs_f64(now as f64 / limit as f64);
            sleep(due.saturating_sub(start.elapsed()));
        }
        if shown.elapsed() > Duration::from_millis(50) {
            show("downloading", received, size);
            shown = Instant::now();
        }
    }
    if received != size {
        return Err(format!("{received} bytes read, {} more expected", size - received).into());
    }
    drop(file);
    fs::rename(part, name)?;
    show("finished", size, size);
    Ok(())
}

struct Body {
    stream: BufReader<TcpStream>,
    left: u64,
}

impl Read for Body {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let most = buffer.len().min(self.left as usize);
        if most == 0 {
            // The server keeps the connection open, so don't wait for more.
            return Ok(0);
        }
        let length = self.stream.read(&mut buffer[..most])?;
        self.left -= length as u64;
        Ok(length)
    }
}

fn get(link: &str, from: u64) -> Result<(u16, Body)> {
    let rest = link.strip_prefix("http://").ok_or("only the test server")?;
    let (host, path) = rest.split_once('/').ok_or("no path")?;
    let mut stream = TcpStream::connect(host)?;
    let range = match from {
        0 => String::new(),
        from => format!("Range: bytes={from}-\r\n"),
    };
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\n{range}Connection: close\r\n\r\n"
    )?;
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line)?;
    let status = line.split(' ').nth(1).ok_or("no status")?.parse()?;
    let mut left = 0;
    loop {
        line.clear();
        if stream.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            left = value.trim().parse()?;
        }
    }
    Ok((status, Body { stream, left }))
}
