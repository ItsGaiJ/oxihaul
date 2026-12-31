//! Makes sure only one app runs for each data folder, and passes requests to it.

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use oxihaul_platform::{Listener, Stream};
use oxihaul_protocol::{Answer, BrowserDownload, Request, VERSION, read, write};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::Command;
use crate::{Result, ui};

/// Longest wait for one answer.
const ANSWER: Duration = Duration::from_secs(10);
/// Longest wait for an app that is still starting or already ending.
const PATIENCE: Duration = Duration::from_secs(25);

/// The right to be the running app.
pub struct Instance {
    lock: File,
    listener: Listener,
}

/// Returns `None` if the app already runs, after showing its window if `show`
/// is set.
pub fn claim(data_dir: &Path, show: bool) -> Result<Option<Instance>> {
    let give_up = Instant::now() + PATIENCE;
    loop {
        // The system releases this lock however the app ends.
        if let Some(lock) = try_lock(data_dir)? {
            let listener = listen(data_dir)?;
            return Ok(Some(Instance { lock, listener }));
        }
        if !show {
            return Ok(None);
        }
        match ask(data_dir, Request::Show) {
            Ok(Answer::Done) => return Ok(None),
            Ok(Answer::Failed { message }) => return Err(message.into()),
            // It is just starting or ending.
            Ok(_) | Err(_) if Instant::now() < give_up => {
                thread::sleep(Duration::from_millis(100));
            }
            Ok(_) | Err(_) => {
                return Err("Oxihaul is already running, but it doesn't answer.".into());
            }
        }
    }
}

/// Opens the channel. The system can keep the one of an app that just ended for
/// a moment longer than its lock.
fn listen(data_dir: &Path) -> io::Result<Listener> {
    let give_up = Instant::now() + Duration::from_secs(3);
    loop {
        match oxihaul_platform::listen(data_dir) {
            Err(_) if Instant::now() < give_up => thread::sleep(Duration::from_millis(20)),
            result => return result,
        }
    }
}

/// Ends the running app, if there is one, and waits until it's gone. `request`
/// says how.
pub fn end(data_dir: &Path, request: &Request) -> Result<()> {
    let give_up = Instant::now() + PATIENCE;
    while try_lock(data_dir)?.is_none() {
        if Instant::now() >= give_up {
            return Err("Oxihaul didn't end in time.".into());
        }
        let _ = ask(data_dir, request.clone());
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn try_lock(data_dir: &Path) -> io::Result<Option<File>> {
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join("app.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn ask(data_dir: &Path, request: Request) -> io::Result<Answer> {
    let (sender, receiver) = mpsc::channel();
    let data_dir = data_dir.to_path_buf();
    // In a thread, because pipes can't time out by themselves.
    thread::spawn(move || {
        let answer = oxihaul_platform::connect(&data_dir).and_then(|mut stream| {
            write(&mut stream, &request)?;
            read(&mut stream)
        });
        let _ = sender.send(answer);
    });
    receiver
        .recv_timeout(ANSWER)
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

impl Instance {
    /// Answers requests in the background. The app stays the only one until the
    /// returned lock is dropped.
    pub fn serve(self, commands: UnboundedSender<Command>) -> File {
        thread::spawn(move || {
            loop {
                match self.listener.accept() {
                    // Each in its own thread, so a silent program blocks nobody.
                    Ok(stream) => {
                        let commands = commands.clone();
                        thread::spawn(move || {
                            if let Err(error) = serve_one(stream, &commands) {
                                tracing::debug!("a request failed: {error}");
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!("the local channel failed: {error}");
                        thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        });
        self.lock
    }
}

fn serve_one(mut stream: Stream, commands: &UnboundedSender<Command>) -> io::Result<()> {
    let answer = match read(&mut stream)? {
        // Neither needs the interface, so a busy window doesn't delay them.
        Request::Hello | Request::Knock => Answer::Hello { version: VERSION },
        Request::AddDownload(download) => return catch(stream, download, commands),
        Request::ListFormats(page) => wait(commands, |reply| Command::ListFormats(page, reply)),
        Request::StartMedia { page, choice } => {
            wait(commands, |reply| Command::StartMedia(page, choice, reply))
        }
        Request::GetHelpers { start, engine } => wait(commands, |reply| Command::AskHelpers {
            start,
            engine,
            reply,
        }),
        Request::Site(site) => wait(commands, |reply| Command::Site(site, reply)),
        Request::ScanPage(part) => wait(commands, |reply| Command::ScanPage(part, reply)),
        Request::ScanLink(link) => wait(commands, |reply| Command::ScanLink(link, reply)),
        request => answer(request),
    };
    write(&mut stream, &answer)
}

/// Takes a download over from the browser.
fn catch(
    mut stream: Stream,
    download: BrowserDownload,
    commands: &UnboundedSender<Command>,
) -> io::Result<()> {
    let (reply, caught) = mpsc::channel();
    let _ = commands.send(Command::Catch(download, reply));
    let (answer, id) = match caught.recv() {
        Ok(Ok(id)) => (Answer::Done, Some(id)),
        Ok(Err(message)) => (Answer::Failed { message }, None),
        Err(_) => (Answer::Quitting, None),
    };
    let written = write(&mut stream, &answer);
    if let Some(id) = id {
        // If nobody hears the answer, the browser gave up waiting and downloads
        // the file itself.
        let _ = commands.send(match written {
            Ok(()) => Command::Keep(id),
            Err(_) => Command::GiveBack(id),
        });
    }
    written
}

/// Leaves a request to the backend. Finding formats can take a minute.
fn wait(
    commands: &UnboundedSender<Command>,
    command: impl FnOnce(mpsc::Sender<Answer>) -> Command,
) -> Answer {
    let (reply, answer) = mpsc::channel();
    let _ = commands.send(command(reply));
    answer.recv().unwrap_or(Answer::Quitting)
}

fn answer(request: Request) -> Answer {
    let (sender, receiver) = mpsc::channel();
    let sent = ui::run(move |ui| {
        let _ = sender.send(ui.answer(request));
    });
    if sent {
        // Without an answer, the interface ended before it got to the request.
        receiver.recv_timeout(ANSWER).unwrap_or(Answer::Quitting)
    } else {
        Answer::Quitting
    }
}
