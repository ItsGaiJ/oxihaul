//! Hands downloads to the real app the way the Firefox extension does.
//!
//! These tests need a screen. On a Linux server, run them with `xvfb-run`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use oxihaul_engine::{Config, Engine, Problem, Settings, SiteRule, State};
use oxihaul_media::{Fetch, Helper, Media};
use oxihaul_platform::{Error, PretendBrowser, Stream, visible_windows};
use oxihaul_protocol::{
    Answer, BrowserDownload, FormatKind, Request, SiteChoice, VERSION, VideoPage, read, write,
};
use oxihaul_test_server::{Behaviour, TestServer};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(60);

/// Folders for one app. The app ends with them.
struct Setup {
    server: TestServer,
    engine: Engine,
    app: Mutex<Option<Child>>,
    /// Last, because the database must be closed before it can be deleted.
    dir: TempDir,
}

impl Setup {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(Config::new(dir.path().join("data"))).unwrap();
        let settings = Settings {
            folder: Some(dir.path().join("files")),
            start_without_asking: true,
            ..Settings::default()
        };
        engine.save_settings(settings).await.unwrap();
        Self {
            dir,
            server: TestServer::start().await,
            engine,
            app: Mutex::default(),
        }
    }

    /// Starts the app with only its tray icon.
    async fn with_app() -> Self {
        let test = Self::new().await;
        test.start_app();
        test
    }

    fn start_app(&self) {
        let app = Command::new(env!("CARGO_BIN_EXE_oxihaul"))
            .args(["--tray", "--no-notifications", "--data-dir"])
            .arg(self.data_dir())
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        // It ends when the test asks it to.
        *self.app.lock().unwrap() = Some(app);
        let give_up = Instant::now() + PATIENCE;
        while oxihaul_platform::connect(&self.data_dir()).is_err() {
            assert!(Instant::now() < give_up, "the app didn't start");
            sleep(Duration::from_millis(20));
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("files").join(name)
    }

    fn send(&self, request: &Request) -> Stream {
        let mut app = oxihaul_platform::connect(&self.data_dir()).unwrap();
        write(&mut app, request).unwrap();
        app
    }

    fn ask(&self, request: &Request) -> Answer {
        read(&mut self.send(request)).unwrap()
    }

    /// Waits until the app shows this many windows, where the system can tell.
    fn wait_for_windows(&self, wanted: usize) {
        let app = self.app.lock().unwrap();
        let give_up = Instant::now() + PATIENCE;
        loop {
            match visible_windows(app.as_ref().unwrap()) {
                Ok(count) if count == wanted => return,
                Ok(count) => assert!(Instant::now() < give_up, "{count} windows"),
                Err(Error::Unsupported(_)) => return,
                Err(error) => panic!("{error}"),
            }
            sleep(Duration::from_millis(20));
        }
    }

    async fn is_empty(&self) -> bool {
        self.engine.list().await.unwrap().is_empty()
    }

    async fn wait_until_empty(&self) {
        let give_up = Instant::now() + PATIENCE;
        while !self.is_empty().await {
            assert!(Instant::now() < give_up, "a download is left");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_until_done(&self) {
        let give_up = Instant::now() + PATIENCE;
        loop {
            let downloads = self.engine.list().await.unwrap();
            if downloads.iter().any(|one| one.state == State::Done) {
                return;
            }
            assert!(Instant::now() < give_up, "{downloads:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        // Ends the app, also after a failed test.
        if let Ok(mut app) = oxihaul_platform::connect(&self.data_dir()) {
            let _ = write(&mut app, &Request::Quit);
            let _ = read::<Answer>(&mut app);
            // It holds this lock until its very end.
            if let Ok(lock) = fs::File::open(self.data_dir().join("app.lock")) {
                let give_up = Instant::now() + Duration::from_secs(20);
                while lock.try_lock().is_err() && Instant::now() < give_up {
                    sleep(Duration::from_millis(20));
                }
            }
        }
    }
}

fn download(url: String, size: Option<u64>) -> Request {
    Request::AddDownload(BrowserDownload {
        url,
        page_url: Some("http://a.test/page".into()),
        cookies: Some("a=1; b=é".into()),
        user_agent: Some("Firefox/162.0".into()),
        file_name: None,
        disposition: None,
        size,
        shown_url: None,
        chosen: false,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn takes_what_works_and_leaves_the_rest() {
    let test = Setup::with_app().await;
    assert_eq!(
        test.ask(&Request::Hello),
        Answer::Hello { version: VERSION }
    );
    let refused = |answer: Answer| matches!(answer, Answer::Failed { .. });

    let gone = Behaviour {
        expired: Some(403),
        ..Behaviour::new(1000)
    };
    let link = test.server.add("/gone", gone);
    assert!(refused(test.ask(&download(link, Some(1000)))), "gone");

    let busy = Behaviour {
        busy_left: 1,
        ..Behaviour::new(1000)
    };
    let link = test.server.add("/busy", busy);
    assert!(refused(test.ask(&download(link, None))), "busy");

    // As when a login page comes instead of the file.
    let link = test.server.add("/other", Behaviour::page("Log in"));
    assert!(refused(test.ask(&download(link, Some(1000)))), "other size");

    for link in ["file:///etc/passwd", "ftp://a.test/b", "nonsense"] {
        assert!(refused(test.ask(&download(link.into(), None))), "{link}");
    }
    let mut bad = download(test.server.url("/other"), None);
    if let Request::AddDownload(download) = &mut bad {
        download.cookies = Some("a=1\r\nx: y".into());
    }
    assert!(refused(test.ask(&bad)), "two headers in one");
    assert!(test.is_empty().await, "nothing is left of them");
    let files = fs::read_dir(test.file("")).map_or(0, Iterator::count);
    assert_eq!(files, 0);
    test.wait_for_windows(0);

    // The page chooses the name, but not the folder.
    let file = Behaviour::new(3_000_000);
    let link = test.server.add("/a.bin", file.clone());
    let mut request = download(link, Some(file.size));
    if let Request::AddDownload(download) = &mut request {
        download.file_name = Some("../../a.bin".into());
    }
    assert_eq!(test.ask(&request), Answer::Done);
    // The main window shows that it began.
    test.wait_for_windows(1);
    test.wait_until_done().await;
    assert!(fs::read(test.file("a.bin")).unwrap() == file.read(0, 3_000_000));
    for request in test.server.stats("/a.bin").requests {
        assert_eq!(request.headers["cookie"], "a=1; b=é");
        assert_eq!(request.headers["referer"], "http://a.test/page");
        assert_eq!(request.headers["user-agent"], "Firefox/162.0");
    }
}

/// The browser would only fill the same disk.
#[tokio::test(flavor = "multi_thread")]
async fn keeps_a_file_that_has_no_room() {
    let test = Setup::with_app().await;
    // More than a test machine has, less than file systems allow.
    let huge = Behaviour::new(8 << 40);
    let link = test.server.add("/a.bin", huge.clone());
    // Still not if it's another file than the browser got.
    let other = test.ask(&download(link.clone(), Some(1000)));
    assert!(matches!(other, Answer::Failed { .. }));
    test.wait_until_empty().await;

    assert_eq!(test.ask(&download(link, Some(huge.size))), Answer::Done);
    let downloads = test.engine.list().await.unwrap();
    let [waits] = downloads.as_slice() else {
        panic!("{downloads:?}");
    };
    assert_eq!(waits.state, State::Paused);
    assert_eq!(waits.problem, Some(Problem::DiskFull));
    assert_eq!(waits.file_name.as_deref(), Some("a.bin"));
    assert_eq!(fs::read_dir(test.file("")).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_decide_what_stays_with_the_browser() {
    let test = Setup::new().await;
    let settings = Settings {
        left_types: "pdf".into(),
        ..test.engine.settings().await.unwrap()
    };
    test.engine.save_settings(settings).await.unwrap();
    test.start_app();
    let refused = |answer: Answer| matches!(answer, Answer::Failed { .. });

    let link = test.server.add("/a", Behaviour::new(1000));
    let mut named = download(link, Some(1000));
    if let Request::AddDownload(download) = &mut named {
        download.disposition = Some("attachment; filename=\"b.pdf\"".into());
    }
    assert!(refused(test.ask(&named)), "its type");

    let mut rule = SiteRule {
        site: "127.0.0.1".into(),
        connections: None,
        never_catch: true,
    };
    // A running app sees changes at once.
    test.engine.save_site_rule(rule.clone()).await.unwrap();
    let request = download(test.server.url("/a"), Some(1000));
    assert!(refused(test.ask(&request)), "its site");
    // Some links work only once, so the server must not have heard of these.
    assert_eq!(test.server.stats("/a").requests.len(), 0);
    assert!(test.is_empty().await);

    rule.never_catch = false;
    test.engine.save_site_rule(rule).await.unwrap();
    assert_eq!(test.ask(&request), Answer::Done);
    test.wait_until_done().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_extension_changes_the_rule_for_a_site() {
    let test = Setup::with_app().await;
    let page = "http://www.a.test/page";
    let ask = |left| {
        let url = page.into();
        test.ask(&Request::Site(SiteChoice { url, left }))
    };
    let answer = |left| Answer::Site {
        site: "a.test".into(),
        left,
    };
    assert_eq!(test.ask(&Request::Knock), test.ask(&Request::Hello));
    assert_eq!(ask(None), answer(false));
    assert_eq!(ask(Some(true)), answer(true));
    assert_eq!(ask(None), answer(true));
    assert_eq!(test.engine.site_rules().await.unwrap().len(), 1);

    // The file is on another site than its page.
    let link = test.server.add("/a", Behaviour::new(1000));
    let mut request = download(link, Some(1000));
    let set = |request: &mut Request, chosen| {
        if let Request::AddDownload(download) = request {
            download.shown_url = Some(page.into());
            download.chosen = chosen;
        }
    };
    set(&mut request, false);
    assert!(matches!(test.ask(&request), Answer::Failed { .. }));
    assert_eq!(test.server.stats("/a").requests.len(), 0);
    // Someone chose Oxihaul for this one.
    set(&mut request, true);
    assert_eq!(test.ask(&request), Answer::Done);
    test.wait_until_done().await;

    assert_eq!(ask(Some(false)), answer(false));
    assert!(test.engine.site_rules().await.unwrap().is_empty());
    let url = "about:blank".into();
    let nowhere = Request::Site(SiteChoice { url, left: None });
    assert!(matches!(test.ask(&nowhere), Answer::Failed { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_hangs_leaves_the_file_to_the_browser() {
    let test = Setup::with_app().await;
    let silent = Behaviour {
        silent: true,
        ..Behaviour::new(1000)
    };
    let link = test.server.add("/silent", silent);
    let start = Instant::now();
    let answer = test.ask(&download(link, None));
    assert!(matches!(answer, Answer::Failed { .. }), "{answer:?}");
    // The extension waits 12 seconds.
    assert!(start.elapsed() < Duration::from_secs(11));
    assert!(test.is_empty().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_that_gives_up_gets_its_download_back() {
    let test = Setup::with_app().await;
    let slow = Behaviour {
        speed: Some(100_000),
        ..Behaviour::new(5_000_000)
    };
    let link = test.server.add("/slow", slow);
    // Hang up before the answer.
    drop(test.send(&download(link, None)));
    let give_up = Instant::now() + PATIENCE;
    while test.server.stats("/slow").requests.is_empty() {
        assert!(Instant::now() < give_up, "the app never tried");
        sleep(Duration::from_millis(10));
    }
    test.wait_until_empty().await;
    assert_eq!(fs::read_dir(test.file("")).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_while_the_user_is_asked() {
    let test = Setup::new().await;
    let settings = Settings {
        start_without_asking: false,
        ..test.engine.settings().await.unwrap()
    };
    test.engine.save_settings(settings).await.unwrap();
    test.start_app();
    let file = Behaviour::new(100_000);
    for name in ["a.bin", "b.bin"] {
        let link = test.server.add(&format!("/{name}"), file.clone());
        let start = Instant::now();
        assert_eq!(test.ask(&download(link, None)), Answer::Done);
        assert!(start.elapsed() < Duration::from_secs(5), "waited for one");
    }
    // Only the first question: the main window opens after an answer.
    test.wait_for_windows(1);
    // Nobody answers, and the app quits: both files are still there.
    let give_up = Instant::now() + PATIENCE;
    while !(test.file("a.bin").exists() && test.file("b.bin").exists()) {
        assert!(Instant::now() < give_up, "a question stopped a download");
        sleep(Duration::from_millis(20));
    }
    assert_eq!(test.ask(&Request::Quit), Answer::Quitting);
    for name in ["a.bin", "b.bin"] {
        assert!(fs::read(test.file(name)).unwrap() == file.read(0, 100_000));
    }
}

/// The bridge with its pipes, as Firefox starts it.
struct Bridge(Child, ChildStdin, ChildStdout);

fn bridge(test: &Setup, browser: &PretendBrowser) -> Bridge {
    let program = Path::new(env!("CARGO_BIN_EXE_oxihaul"));
    let name = program.file_name().unwrap().to_str().unwrap();
    let program = program.with_file_name(name.replace("oxihaul", "oxihaul-bridge"));
    assert!(program.exists(), "run `cargo build --workspace` first");
    let mut child = Command::new(program)
        .env("OXIHAUL_DATA_DIR", test.data_dir())
        .env("OXIHAUL_NO_NOTIFICATIONS", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    browser.adopt(&child).unwrap();
    let (input, output) = (child.stdin.take(), child.stdout.take());
    Bridge(child, input.unwrap(), output.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridge_starts_an_app_that_outlives_the_browser() {
    let test = Setup::new().await;
    let file = Behaviour::new(100_000);
    let link = test.server.add("/a.bin", file.clone());
    let start = Instant::now();
    let browser = PretendBrowser::new().unwrap();
    let Bridge(mut child, mut input, mut output) = bridge(&test, &browser);
    write(&mut input, &Request::Hello).unwrap();
    let hello = Answer::Hello { version: VERSION };
    assert_eq!(read::<Answer>(&mut output).unwrap(), hello);
    println!("the app answered after {:?}", start.elapsed());
    write(&mut input, &download(link.clone(), None)).unwrap();
    assert_eq!(read::<Answer>(&mut output).unwrap(), Answer::Done);
    // The browser closes, and takes the bridge with it.
    drop(browser);
    child.wait().unwrap();
    test.wait_until_done().await;
    assert!(fs::read(test.file("a.bin")).unwrap() == file.read(0, 100_000));

    // With the app running, one more is quick.
    let browser = PretendBrowser::new().unwrap();
    let start = Instant::now();
    let Bridge(mut child, mut input, mut output) = bridge(&test, &browser);
    write(&mut input, &Request::Hello).unwrap();
    assert_eq!(read::<Answer>(&mut output).unwrap(), hello);
    write(&mut input, &download(link, None)).unwrap();
    assert_eq!(read::<Answer>(&mut output).unwrap(), Answer::Done);
    println!("a second download took {:?}", start.elapsed());
    drop(input);
    child.wait().unwrap();
}

fn video_page(test: &Setup) -> VideoPage {
    let link = |name: &str| test.server.url(name);
    let page = serde_json::json!({"title": "Clip", "duration": 10, "formats": [
        {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720,
         "filesize": 300_000, "protocol": "https", "url": link("/v")},
        {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128,
         "filesize": 100_000, "protocol": "https", "url": link("/a")},
    ]});
    test.server.add("/v", Behaviour::new(300_000));
    test.server.add("/a", Behaviour::new(100_000));
    VideoPage {
        url: test.server.add("/watch", Behaviour::page(page.to_string())),
        referer: Some("http://a.test/around".into()),
        media_url: None,
        streams: Vec::new(),
        title: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_is_chosen_from_a_list() {
    let test = Setup::new().await;
    oxihaul_stand_in::install(&test.data_dir(), &[Helper::YtDlp, Helper::Ffmpeg]);
    test.start_app();
    let page = video_page(&test);
    let answer = test.ask(&Request::ListFormats(page.clone()));
    let Answer::Formats { formats } = answer else {
        panic!("{answer:?}");
    };
    let ids: Vec<_> = formats.iter().map(|format| format.id.as_str()).collect();
    assert_eq!(ids, ["video-720-mp4", "audio-m4a", "mp3"]);
    assert_eq!(
        (formats[0].height, formats[0].size),
        (Some(720), Some(400_000))
    );

    let start = |choice: &str| Request::StartMedia {
        page: page.clone(),
        choice: choice.into(),
    };
    let answer = test.ask(&start("video-9999-mp4"));
    assert!(matches!(answer, Answer::Failed { .. }), "{answer:?}");
    assert!(test.is_empty().await);
    test.wait_for_windows(0);
    assert_eq!(test.ask(&start("audio-m4a")), Answer::Done);
    test.wait_until_done().await;
    // The main window shows that it began.
    test.wait_for_windows(1);
    let sound = Behaviour::new(100_000).read(0, 100_000);
    assert!(fs::read(test.file("Clip.m4a")).unwrap() == sound);
    let download = test.engine.list().await.unwrap().remove(0);
    assert_eq!(download.page_url.as_deref(), Some("http://a.test/around"));

    let nothing = VideoPage {
        url: test.server.add("/text", Behaviour::page("<p>")),
        ..page
    };
    let answer = test.ask(&Request::ListFormats(nothing));
    assert!(matches!(answer, Answer::Failed { .. }), "{answer:?}");
}

/// Nothing is downloaded before the user agrees to it.
#[tokio::test(flavor = "multi_thread")]
async fn the_programs_for_video_come_only_when_asked() {
    let test = Setup::with_app().await;
    let page = video_page(&test);
    let answer = test.ask(&Request::ListFormats(page));
    // On other systems, installed ones could take their place.
    if answer == Answer::NeedsHelpers {
        assert!(!test.data_dir().join("helpers").exists());
    } else {
        assert!(matches!(
            answer,
            Answer::Formats { .. } | Answer::Failed { .. }
        ));
    }
    // This only shows the settings.
    assert_eq!(test.ask(&Request::SetUpVideo), Answer::Done);
    sleep(Duration::from_secs(1));
    assert!(!test.data_dir().join("helpers").exists());
}

/// Gets the real programs and downloads a real video. Set `OXIHAUL_TEST_VIDEO`
/// to the link of a page with one that may be downloaded freely.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the internet, and downloads about 150 MB"]
async fn a_video_from_a_real_site() {
    let url = std::env::var("OXIHAUL_TEST_VIDEO").expect("set OXIHAUL_TEST_VIDEO");
    let test = Setup::with_app().await;
    let page = VideoPage {
        url,
        referer: None,
        media_url: None,
        streams: Vec::new(),
        title: None,
    };
    let start = Instant::now();
    let mut answer = test.ask(&Request::ListFormats(page.clone()));
    println!("{answer:?}");
    if answer == Answer::NeedsHelpers {
        let media = Media::new(&test.data_dir());
        let mut fetch = media.fetch(media.missing().unwrap());
        let end = fetch.wait_for(|now| !matches!(now, Fetch::Running { .. }));
        assert_eq!(*end.await.unwrap(), Fetch::Done);
        println!("programs after {:?}", start.elapsed());
        answer = test.ask(&Request::ListFormats(page.clone()));
    }
    let Answer::Formats { formats, .. } = answer else {
        panic!("{answer:?}");
    };
    for format in &formats {
        println!("{format:?}");
    }

    // The smallest video, the original sound and an MP3.
    let mut videos = formats.iter().filter(|one| one.kind == FormatKind::Video);
    let sounds = formats.iter().filter(|one| one.kind != FormatKind::Video);
    let chosen: Vec<_> = videos.next_back().into_iter().chain(sounds).collect();
    for format in &chosen {
        let request = Request::StartMedia {
            page: page.clone(),
            choice: format.id.clone(),
        };
        assert_eq!(test.ask(&request), Answer::Done, "{format:?}");
    }
    let give_up = Instant::now() + Duration::from_secs(600);
    let done = loop {
        let downloads = test.engine.list().await.unwrap();
        if downloads.iter().all(|one| !one.state.is_active()) {
            break downloads;
        }
        assert!(Instant::now() < give_up, "{downloads:?}");
        sleep(Duration::from_millis(500));
    };
    assert_eq!(done.len(), chosen.len());
    let ffmpeg = test.engine.media().helpers().find(Helper::Ffmpeg).unwrap();
    for (download, format) in done.iter().zip(&chosen) {
        assert_eq!(download.state, State::Done, "{download:?}");
        let file = download.path().unwrap();
        println!("{file:?}: {:?} bytes", download.size);
        // Plays all of it, without showing it.
        let mut command = Command::new(&ffmpeg.program);
        command.args(["-v", "error", "-xerror", "-i"]).arg(&file);
        if format.kind == FormatKind::Video {
            command.args(["-map", "0:v"]);
        } else {
            command.args(["-map", "0:a"]);
        }
        let output = command.args(["-f", "null", "-"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        if let Some(folder) = std::env::var_os("OXIHAUL_TEST_COPY") {
            fs::copy(&file, Path::new(&folder).join(file.file_name().unwrap())).unwrap();
        }
    }
    let files = fs::read_dir(test.dir.path().join("files")).unwrap();
    assert_eq!(files.count(), done.len(), "something else is left");
}
