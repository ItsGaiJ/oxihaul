//! Sends the links of a page to the real app the way the Firefox extension does, and
//! copies links while it runs.
//!
//! These tests need a screen. On a Linux server, run them with `xvfb-run`.

use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use oxihaul_engine::{Config, Engine, Settings};
use oxihaul_platform::{BorrowedClipboard, Error, press_hotkey, visible_windows};
use oxihaul_protocol::{Answer, LinkPlace, LinkScan, PageLink, PageScan, Request, read, write};
use oxihaul_test_server::{Behaviour, TestServer};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(60);

/// An app with its own data folder, and only its tray icon.
struct App {
    child: Child,
    dir: TempDir,
}

impl App {
    async fn start(settings: Settings) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let engine = Engine::open(Config::new(&data)).unwrap();
        engine.save_settings(settings).await.unwrap();
        drop(engine);
        let log = File::create(dir.path().join("log")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_oxihaul"))
            .env("OXIHAUL_LOG", "oxihaul=debug")
            .stderr(log)
            .args(["--tray", "--no-notifications", "--data-dir"])
            .arg(data)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let app = Self { child, dir };
        wait("start", || {
            oxihaul_platform::connect(&app.data_dir()).is_ok()
        });
        app
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.path().join("log")).unwrap()
    }

    fn ask(&self, request: &Request) -> Answer {
        let mut app = oxihaul_platform::connect(&self.data_dir()).unwrap();
        write(&mut app, request).unwrap();
        read(&mut app).unwrap()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Ok(mut app) = oxihaul_platform::connect(&self.data_dir()) {
            let _ = write(&mut app, &Request::Quit);
            let _ = read::<Answer>(&mut app);
            let give_up = Instant::now() + Duration::from_secs(20);
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < give_up {
                sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let give_up = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < give_up, "the app didn't {what} in time");
        sleep(Duration::from_millis(20));
    }
}

/// `None` where this system can't tell.
fn windows(app: &App) -> Option<usize> {
    match visible_windows(&app.child) {
        Ok(count) => Some(count),
        Err(Error::Unsupported(_)) => None,
        Err(error) => panic!("{error}"),
    }
}

fn part(server: &TestServer, links: &[(String, LinkPlace)], last: bool) -> Request {
    let links = links.iter().map(|(url, place)| PageLink {
        url: url.clone(),
        place: *place,
        name: None,
    });
    Request::ScanPage(PageScan {
        id: "one".into(),
        url: server.url("/page"),
        title: "Page".into(),
        user_agent: Some("Firefox/162.0".into()),
        cookies: Some("session=5ecret".into()),
        links: links.collect(),
        last,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_opens_the_window_and_its_files_are_checked() {
    let server = TestServer::start().await;
    let app = App::start(Settings::default()).await;
    assert!(
        matches!(windows(&app), None | Some(0)),
        "only the tray icon"
    );

    let first = server.add("/a.zip", Behaviour::new(1 << 40));
    let second = server.add("/b.mp4", Behaviour::new(1000));
    let escaped = format!("\"{}\"", second.replace('/', "\\/"));
    server.add("/about", Behaviour::page("About"));
    let third = part(&server, &[(server.url("/about"), LinkPlace::Link)], true);
    let answers = [
        app.ask(&part(&server, &[(first, LinkPlace::Link)], false)),
        app.ask(&part(&server, &[(escaped, LinkPlace::Text)], false)),
    ];
    assert_eq!(answers, [Answer::Done, Answer::Done]);
    sleep(Duration::from_millis(300));
    assert!(
        server.stats("/a.zip").requests.is_empty(),
        "not complete yet"
    );
    assert!(matches!(windows(&app), None | Some(0)), "not complete yet");
    assert_eq!(app.ask(&third), Answer::Done);

    for path in ["/a.zip", "/b.mp4"] {
        wait("ask about a file", || {
            !server.stats(path).requests.is_empty()
        });
        let asked = &server.stats(path).requests[0];
        assert_eq!(asked.method, "HEAD");
        assert_eq!(asked.headers["user-agent"], "Firefox/162.0");
        assert_eq!(asked.headers["referer"], server.url("/page"));
        assert!(!asked.headers.contains_key("cookie"), "nobody chose it yet");
    }
    wait("open the window", || windows(&app) != Some(0));
    assert!(
        server.stats("/about").requests.is_empty(),
        "it's only a page"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_leads_to_a_page() {
    let server = TestServer::start().await;
    let app = App::start(Settings::default()).await;
    let page = Behaviour {
        needs_cookie: Some("session=5ecret".into()),
        ..Behaviour::page("<a href=a.zip>a</a>")
    };
    let url = server.add("/files", page);
    server.add("/a.zip", Behaviour::new(10));
    let link = Request::ScanLink(LinkScan {
        url,
        page_url: Some(server.url("/page")),
        user_agent: None,
        cookies: Some("session=5ecret".into()),
    });
    assert_eq!(app.ask(&link), Answer::Done);
    wait("ask about a file", || {
        !server.stats("/a.zip").requests.is_empty()
    });
    let asked = &server.stats("/a.zip").requests[0];
    assert!(!asked.headers.contains_key("cookie"));
}

/// Uses the real clipboard for a few seconds, and puts back what was there. So it
/// only runs when asked to.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses the user's clipboard"]
async fn nothing_opens_while_links_are_copied() {
    let settings = Settings {
        count_links: true,
        hotkey: true,
        ..Settings::default()
    };
    let app = App::start(settings).await;
    let mut clipboard = match BorrowedClipboard::new() {
        Ok(Some(clipboard)) => clipboard,
        Ok(None) => panic!("the clipboard holds more than plain text: copy a word first"),
        Err(error) => {
            println!("not on this system: {error}");
            return;
        }
    };
    let server = TestServer::start().await;
    for number in 0..15 {
        let link = server.add(&format!("/{number}.zip"), Behaviour::new(10));
        clipboard.copy(&link).unwrap();
        assert_eq!(windows(&app), Some(0), "a window opened");
    }
    let several = format!("{}\n{}", server.url("/0.zip"), server.url("/1.zip"));
    clipboard.copy(&several).unwrap();
    sleep(Duration::from_secs(1));
    assert_eq!(windows(&app), Some(0), "a window opened");
    // Each link counted once, and the log has only their number.
    let log = app.log();
    assert!(log.contains("the tray icon shows 15 copied links"), "{log}");
    assert!(!log.contains("16 copied") && !log.contains(".zip"), "{log}");
    for number in 0..15 {
        let requests = server.stats(&format!("/{number}.zip")).requests;
        assert!(requests.is_empty(), "nobody asked for that");
    }
    // Only the key opens the window, and it looks at what was copied last.
    press_hotkey().unwrap();
    wait("open its window", || windows(&app) == Some(1));
    for name in ["/0.zip", "/1.zip"] {
        wait("ask about a file", || {
            !server.stats(name).requests.is_empty()
        });
    }
    assert!(server.stats("/2.zip").requests.is_empty());
}
