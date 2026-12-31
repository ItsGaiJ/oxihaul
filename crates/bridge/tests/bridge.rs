//! Talks to the real bridge the way Firefox does. The test plays the app.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use oxihaul_platform::{Listener, Stream};
use oxihaul_protocol::{Answer, Request, VERSION, read, write};
use tempfile::TempDir;

/// Held while a program starts or is copied. On Linux, a program that starts
/// during the copy briefly holds the new file open, and the copy can't run.
static PROGRAMS: Mutex<()> = Mutex::new(());

struct Bridge {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
}

impl Bridge {
    fn start(program: &Path, data_dir: &Path) -> Self {
        let programs = PROGRAMS.lock().unwrap();
        let mut child = Command::new(program)
            // Firefox passes these two.
            .args(["manifest.json", oxihaul_protocol::EXTENSION])
            .env("OXIHAUL_DATA_DIR", data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        drop(programs);
        Self {
            input: child.stdin.take(),
            output: child.stdout.take().unwrap(),
            child,
        }
    }

    fn send(&mut self, text: &str) {
        let input = self.input.as_mut().unwrap();
        let mut data = (text.len() as u32).to_ne_bytes().to_vec();
        data.extend(text.as_bytes());
        input.write_all(&data).unwrap();
        input.flush().unwrap();
    }

    fn answer(&mut self) -> Answer {
        read(&mut self.output).unwrap()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn setup() -> (TempDir, Listener, Bridge) {
    let dir = tempfile::tempdir().unwrap();
    let listener = oxihaul_platform::listen(dir.path()).unwrap();
    let program = Path::new(env!("CARGO_BIN_EXE_oxihaul-bridge"));
    let bridge = Bridge::start(program, dir.path());
    (dir, listener, bridge)
}

fn next(listener: &Listener) -> (Stream, Request) {
    let mut stream = listener.accept().unwrap();
    let request = read(&mut stream).unwrap();
    (stream, request)
}

const DOWNLOAD: &str = r#"{"type":"add_download","url":"http://a.test/é","cookies":"a=1","new":1}"#;

#[test]
fn passes_messages_both_ways() {
    let (_dir, listener, mut bridge) = setup();
    bridge.send(r#"{"type":"hello"}"#);
    let (mut app, request) = next(&listener);
    assert_eq!(request, Request::Hello);
    let hello = Answer::Hello { version: VERSION };
    write(&mut app, &hello).unwrap();
    assert_eq!(bridge.answer(), hello);

    bridge.send(DOWNLOAD);
    let (mut app, request) = next(&listener);
    let Request::AddDownload(download) = request else {
        panic!("{request:?}");
    };
    assert_eq!(download.url, "http://a.test/é");
    assert_eq!(download.cookies.as_deref(), Some("a=1"));
    write(&mut app, &Answer::Done).unwrap();
    assert_eq!(bridge.answer(), Answer::Done);

    // It ends when Firefox closes the line.
    bridge.input.take();
    assert!(bridge.child.wait().unwrap().success());
}

#[test]
fn a_knock_starts_nothing() {
    let (_dir, listener, mut bridge) = setup();
    bridge.send(r#"{"type":"knock"}"#);
    let (mut app, request) = next(&listener);
    assert_eq!(request, Request::Knock);
    write(&mut app, &Answer::Done).unwrap();
    assert_eq!(bridge.answer(), Answer::Done);

    // An empty folder: nobody listens there.
    let dir = tempfile::tempdir().unwrap();
    let program = Path::new(env!("CARGO_BIN_EXE_oxihaul-bridge"));
    let mut bridge = Bridge::start(program, dir.path());
    bridge.send(r#"{"type":"knock"}"#);
    assert_eq!(bridge.answer(), Answer::Asleep);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn an_app_that_hangs_up_means_no() {
    let (_dir, listener, mut bridge) = setup();
    bridge.send(DOWNLOAD);
    drop(next(&listener));
    assert!(matches!(bridge.answer(), Answer::Failed { .. }));
}

#[test]
fn the_app_notices_when_firefox_gives_up() {
    let (_dir, listener, mut bridge) = setup();
    bridge.send(DOWNLOAD);
    let (mut app, _) = next(&listener);
    bridge.input.take();
    bridge.child.wait().unwrap();
    // The app is still working on it, and only then answers.
    assert!(write(&mut app, &Answer::Done).is_err());
}

#[test]
fn only_passes_on_what_browsers_may_ask() {
    let (_dir, listener, mut bridge) = setup();
    for text in [r#"{"type":"quit"}"#, r#"{"type":"close"}"#] {
        bridge.send(text);
        assert!(matches!(bridge.answer(), Answer::Failed { .. }), "{text}");
    }
    // The app hears only this one.
    bridge.send(r#"{"type":"hello"}"#);
    assert_eq!(next(&listener).1, Request::Hello);
}

#[test]
fn nonsense_gets_an_answer_and_ends_the_bridge() {
    for text in ["", "{}", r#"{"type":"fly"}"#, "\u{0}"] {
        let (_dir, _listener, mut bridge) = setup();
        bridge.send(text);
        assert!(matches!(bridge.answer(), Answer::Failed { .. }), "{text}");
        let end = bridge.output.read(&mut [0]).unwrap_or(0);
        assert_eq!(end, 0, "{text}");
    }
    let (_dir, _listener, mut bridge) = setup();
    let huge = u32::MAX.to_ne_bytes();
    bridge.input.as_mut().unwrap().write_all(&huge).unwrap();
    assert!(matches!(bridge.answer(), Answer::Failed { .. }));
}

#[test]
fn says_so_when_the_app_is_missing() {
    // A copy with nothing next to it.
    let dir = tempfile::tempdir().unwrap();
    let original = Path::new(env!("CARGO_BIN_EXE_oxihaul-bridge"));
    let copy = dir.path().join(original.file_name().unwrap());
    {
        let _programs = PROGRAMS.lock().unwrap();
        fs::copy(original, &copy).unwrap();
    }
    let start = Instant::now();
    let mut bridge = Bridge::start(&copy, dir.path());
    bridge.send(DOWNLOAD);
    assert!(matches!(bridge.answer(), Answer::Failed { .. }));
    assert!(start.elapsed() < Duration::from_secs(10), "at once");
}

#[test]
fn the_line_of_a_silent_app_stays_open() {
    // The extension decides how long to wait, not the bridge.
    let (_dir, listener, mut bridge) = setup();
    bridge.send(DOWNLOAD);
    let (mut app, _) = next(&listener);
    thread::sleep(Duration::from_millis(500));
    assert!(bridge.child.try_wait().unwrap().is_none());
    write(&mut app, &Answer::Done).unwrap();
    assert_eq!(bridge.answer(), Answer::Done);
    let error = read::<Request>(&mut app).unwrap_err();
    assert_ne!(error.kind(), ErrorKind::InvalidData, "one request each");
}
