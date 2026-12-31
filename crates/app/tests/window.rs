//! Runs the real app and talks to it the way other programs do.
//!
//! These tests need a screen. On a Linux server, run them with `xvfb-run`.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use oxihaul_engine::{Config, DEFAULT_CONNECTIONS, Download, Engine, NewDownload, Settings, State};
use oxihaul_protocol::{Answer, Request, read, write};
use oxihaul_test_server::{Behaviour, TestServer};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(60);

/// An app with its own data folder, so it never meets the user's own.
struct App {
    dir: TempDir,
    child: Child,
}

impl App {
    fn start(dir: TempDir, options: &[&str]) -> Self {
        let child = command(&dir, options).spawn().unwrap();
        wait_until("answer", || answers(&dir));
        Self { dir, child }
    }

    fn ask(&self, request: Request) -> Answer {
        let mut stream = oxihaul_platform::connect(&data_dir(&self.dir)).unwrap();
        write(&mut stream, &request).unwrap();
        read(&mut stream).unwrap()
    }

    fn has_ended(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    fn wait_for_end(&mut self) {
        wait_until("end", || self.has_ended());
    }

    /// Starts the app again after it ended.
    fn start_again(&mut self, options: &[&str]) {
        self.child = command(&self.dir, options).spawn().unwrap();
        wait_until("answer", || answers(&self.dir));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Only matters after a failed test.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let give_up = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < give_up, "the app didn't {what} in time");
        sleep(Duration::from_millis(50));
    }
}

fn answers(dir: &TempDir) -> bool {
    oxihaul_platform::connect(&data_dir(dir)).is_ok()
}

fn data_dir(dir: &TempDir) -> PathBuf {
    dir.path().join("data")
}

fn command(dir: &TempDir, options: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oxihaul"));
    command
        .arg("--data-dir")
        .arg(data_dir(dir))
        .arg("--no-notifications")
        .args(options)
        .stdin(Stdio::null());
    command
}

/// The same database the app uses, seen from outside.
fn engine(dir: &TempDir) -> Engine {
    Engine::open(Config::new(data_dir(dir))).unwrap()
}

async fn only(engine: &Engine) -> Download {
    let mut downloads = engine.list().await.unwrap();
    assert_eq!(downloads.len(), 1);
    downloads.remove(0)
}

async fn wait_for(engine: &Engine, state: State) -> Download {
    let give_up = Instant::now() + PATIENCE;
    loop {
        let download = only(engine).await;
        if download.state == state {
            return download;
        }
        assert!(Instant::now() < give_up, "still {download:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_and_closing_the_window_20_times_leaves_a_download_alone() {
    const SIZE: usize = 60_000_000;
    const CONNECTIONS: usize = DEFAULT_CONNECTIONS as usize;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let file = Behaviour {
        // Slow enough to outlast the test, until the limit is lifted.
        speed: Some(100_000),
        ..Behaviour::new(SIZE as u64)
    };
    let link = server.add("/a.bin", file.clone());
    let engine = engine(&dir);
    let new = NewDownload::new(link, dir.path().join("files"));
    engine.add(new).await.unwrap();

    let mut app = App::start(dir, &["--tray"]);
    assert_eq!(app.ask(Request::ResumeAll), Answer::Done);
    wait_for(&engine, State::Downloading).await;
    // All connections are open by the time some data is on disk.
    wait_until("download", || server.stats("/a.bin").active == CONNECTIONS);
    let before = server.stats("/a.bin").requests.len();

    let mut written = 0;
    for round in 1..=20 {
        assert_eq!(app.ask(Request::Show), Answer::Done, "round {round}");
        sleep(Duration::from_millis(150));
        assert_eq!(app.ask(Request::Close), Answer::Done, "round {round}");
        sleep(Duration::from_millis(50));
        assert!(!app.has_ended(), "the app ended in round {round}");
        let download = only(&engine).await;
        assert_eq!(download.state, State::Downloading, "round {round}");
        assert!(download.written >= written, "round {round} lost data");
        written = download.written;
    }
    let stats = server.stats("/a.bin");
    assert_eq!(stats.requests.len(), before, "a connection was lost");
    assert_eq!(stats.active, CONNECTIONS, "a connection was lost");
    assert!(written > 0);

    server.change("/a.bin", |file| file.speed = None);
    let done = wait_for(&engine, State::Done).await;
    let data = std::fs::read(done.path().unwrap()).unwrap();
    assert!(data == file.read(0, SIZE), "the file is damaged");

    assert_eq!(app.ask(Request::Quit), Answer::Quitting);
    app.wait_for_end();
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_many_at_once_leaves_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut started: Vec<Child> = (0..4)
        .map(|_| command(&dir, &[]).spawn().unwrap())
        .collect();
    wait_until("leave one", || {
        started.retain_mut(|child| match child.try_wait().unwrap() {
            Some(status) => {
                assert!(status.success());
                false
            }
            None => true,
        });
        started.len() == 1
    });
    let quit = command(&dir, &["--quit"]).status().unwrap();
    assert!(quit.success());
    assert!(started[0].wait().unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_shows_the_window_of_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::start(dir, &[]);
    for options in [&[][..], &["--tray"]] {
        let second = command(&app.dir, options).status().unwrap();
        assert!(second.success());
        assert!(!app.has_ended());
    }
    // It returns only once the first app is gone.
    let quit = command(&app.dir, &["--quit"]).status().unwrap();
    assert!(quit.success());
    app.wait_for_end();
    assert!(app.child.wait().unwrap().success());
    let again = command(&app.dir, &["--quit"]).status().unwrap();
    assert!(again.success(), "nothing to quit is fine");
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_pauses_and_a_crash_continues_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let file = Behaviour {
        speed: Some(100_000),
        ..Behaviour::new(20_000_000)
    };
    let link = server.add("/a.bin", file.clone());
    let engine = engine(&dir);
    let new = NewDownload::new(link, dir.path().join("files"));
    engine.add(new).await.unwrap();

    let mut app = App::start(dir, &["--tray"]);
    app.ask(Request::ResumeAll);
    wait_for(&engine, State::Downloading).await;
    assert_eq!(app.ask(Request::Quit), Answer::Quitting);
    app.wait_for_end();
    let paused = only(&engine).await;
    assert_eq!((paused.state, paused.problem), (State::Paused, None));

    app.start_again(&["--tray"]);
    sleep(Duration::from_millis(500));
    assert_eq!(
        only(&engine).await.state,
        State::Paused,
        "the user paused it"
    );
    app.ask(Request::ResumeAll);
    wait_for(&engine, State::Downloading).await;

    app.child.kill().unwrap();
    app.child.wait().unwrap();
    server.change("/a.bin", |file| file.speed = None);
    app.start_again(&["--tray"]);
    let done = wait_for(&engine, State::Done).await;
    let data = std::fs::read(done.path().unwrap()).unwrap();
    assert!(data == file.read(0, 20_000_000), "the file is damaged");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_is_replaced_goes_on_where_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let engine = engine(&dir);
    let settings = Settings {
        at_once: 1,
        ..Settings::default()
    };
    engine.save_settings(settings).await.unwrap();
    for path in ["/a", "/b"] {
        let file = Behaviour {
            speed: Some(100_000),
            ..Behaviour::new(3_000_000)
        };
        let new = NewDownload::new(server.add(path, file), dir.path().join("files"));
        engine.add(new).await.unwrap();
    }
    let states = async || {
        let list = engine.list().await.unwrap();
        let state = |one: &Download| (one.state, one.waiting);
        [state(&list[0]), state(&list[1])]
    };

    let mut app = App::start(dir, &["--tray"]);
    app.ask(Request::ResumeAll);
    let give_up = Instant::now() + PATIENCE;
    while states().await != [(State::Downloading, false), (State::Queued, true)] {
        assert!(Instant::now() < give_up, "{:?}", states().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // As the installer does it.
    let suspend = command(&app.dir, &["--suspend"]).status().unwrap();
    assert!(suspend.success());
    app.wait_for_end();
    assert_eq!(states().await, [(State::Queued, true); 2]);

    app.start_again(&["--tray"]);
    // Both, one after the other.
    for path in ["/a", "/b"] {
        server.change(path, |file| file.speed = None);
    }
    while states().await != [(State::Done, false); 2] {
        assert!(Instant::now() < give_up, "{:?}", states().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_place_of_the_window_is_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir);
    let place = async || engine.settings().await.unwrap().window;
    assert_eq!(place().await, None);
    let mut app = App::start(dir, &[]);
    app.ask(Request::Quit);
    app.wait_for_end();
    let first = place().await.expect("quitting saves it");

    let mut moved = engine.settings().await.unwrap();
    let wider = oxihaul_engine::Place {
        width: first.width + 40,
        ..first
    };
    moved.window = Some(wider);
    // This one has no limit yet, so the app must keep it too.
    moved.speed_limit = Some(1 << 20);
    engine.save_settings(moved.clone()).await.unwrap();
    app.start_again(&[]);
    app.ask(Request::Close);
    app.ask(Request::Quit);
    app.wait_for_end();
    assert_eq!(engine.settings().await.unwrap(), moved);
}
