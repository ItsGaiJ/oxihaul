//! Runs yt-dlp and reads what it says.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use oxihaul_platform::Group;
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::Error;

/// Far more than a page's formats need.
const LONGEST_LINE: u64 = 64 << 20;

pub enum Line {
    Out(String),
    Err(String),
}

/// A program and everything that it started. Dropping this stops all of it.
#[derive(Debug)]
pub struct Running {
    child: Child,
    group: Option<Group>,
    lines: mpsc::UnboundedReceiver<Line>,
}

impl Running {
    /// Starts a program in a folder, without a window.
    pub fn start(program: &Path, folder: &Path, arguments: &[String]) -> Result<Self, Error> {
        Self::with(program, folder, arguments, Stdio::null())
    }

    /// The same for a program that waits for what [`Self::tell`] says.
    pub fn waiting(program: &Path, folder: &Path, arguments: &[String]) -> Result<Self, Error> {
        Self::with(program, folder, arguments, Stdio::piped())
    }

    fn with(
        program: &Path,
        folder: &Path,
        arguments: &[String],
        input: Stdio,
    ) -> Result<Self, Error> {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(folder)
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, group) = oxihaul_platform::start_group(&mut command)
            .map_err(|error| Error::Final(format!("yt-dlp can't start: {error}")))?;
        let (sender, lines) = mpsc::unbounded_channel();
        if let Some(out) = child.stdout.take() {
            let sender = sender.clone();
            thread::spawn(move || read(out, |line| sender.send(Line::Out(line)).is_ok()));
        }
        if let Some(err) = child.stderr.take() {
            thread::spawn(move || read(err, |line| sender.send(Line::Err(line)).is_ok()));
        }
        Ok(Self {
            child,
            group: Some(group),
            lines,
        })
    }

    pub fn is_there(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Writes what the program waits for, and that nothing else comes.
    pub fn tell(&mut self, text: &str) -> io::Result<()> {
        match self.child.stdin.take() {
            Some(mut input) => writeln!(input, "{text}"),
            None => Ok(()),
        }
    }

    /// The next line, or `None` once the program says nothing more.
    pub async fn next(&mut self) -> Option<Line> {
        self.lines.recv().await
    }

    pub async fn ended(mut self) -> Result<ExitStatus, Error> {
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(group) = self.group.take() {
                        group.ended();
                    }
                    return Ok(status);
                }
                Ok(None) => sleep(Duration::from_millis(10)).await,
                Err(error) => return Err(Error::Final(format!("yt-dlp is gone: {error}"))),
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            drop(group);
            // It lets go of its files only once it's really gone.
            let _ = self.child.wait();
        }
    }
}

fn read(from: impl Read, mut send: impl FnMut(String) -> bool) {
    let mut from = BufReader::new(from);
    loop {
        let mut line = Vec::new();
        match (&mut from).take(LONGEST_LINE).read_until(b'\n', &mut line) {
            Ok(1..) => {
                let line = String::from_utf8_lossy(&line);
                if !send(line.trim_end().to_owned()) {
                    return;
                }
            }
            _ => return,
        }
    }
}
