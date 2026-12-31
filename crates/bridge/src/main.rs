//! Started by Firefox for each download, to pass its messages to the app.
//!
//! It starts the app if necessary. It decides nothing about downloads: without
//! a good answer from the app, the extension leaves the file to Firefox.

use std::env;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use oxihaul_platform::Stream;
use oxihaul_protocol::{Answer, Request, read, write};

/// Longest wait for the app to start. The extension gives up on its own, mostly
/// earlier.
const PATIENCE: Duration = Duration::from_secs(20);

fn main() {
    let (sender, requests) = mpsc::channel();
    thread::spawn(move || {
        let mut firefox = io::stdin().lock();
        loop {
            let request = read(&mut firefox);
            // Firefox closed the line, because it has its answer or no longer
            // wants one. Ending now tells the app, wherever the main thread is.
            if let Err(error) = &request
                && error.kind() == ErrorKind::UnexpectedEof
            {
                process::exit(0);
            }
            let readable = request.is_ok();
            if sender.send(request).is_err() || !readable {
                return;
            }
        }
    });
    for request in requests {
        let answer = request
            .and_then(pass)
            .unwrap_or_else(|error| Answer::Failed {
                message: error.to_string(),
            });
        if write(&mut io::stdout(), &answer).is_err() {
            return;
        }
    }
}

fn pass(request: Request) -> io::Result<Answer> {
    if !request.is_for_browsers() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    // The app reads the same variable.
    let data_dir = match env::var_os("OXIHAUL_DATA_DIR") {
        Some(folder) => PathBuf::from(folder),
        None => oxihaul_platform::data_dir().map_err(io::Error::other)?,
    };
    let mut app = match (&request, oxihaul_platform::connect(&data_dir)) {
        (_, Ok(app)) => app,
        // Looking at the extension's settings is no reason to start the app.
        (Request::Knock, Err(_)) => return Ok(Answer::Asleep),
        _ => reach(&data_dir)?,
    };
    write(&mut app, &request)?;
    read(&mut app)
}

/// Starts the app and connects to it.
fn reach(data_dir: &Path) -> io::Result<Stream> {
    let program = oxihaul_platform::sibling("oxihaul")?;
    oxihaul_platform::start_detached(&program, &["--tray"])?;
    let give_up = Instant::now() + PATIENCE;
    loop {
        match oxihaul_platform::connect(data_dir) {
            Err(_) if Instant::now() < give_up => thread::sleep(Duration::from_millis(20)),
            result => return result,
        }
    }
}
