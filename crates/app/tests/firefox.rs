//! Clicks links in a real Firefox, with the real extension, bridge and app.
//!
//! Firefox runs without a window, with an empty profile and a registration of
//! its own, so nothing of the user's is touched. How to run it is in
//! `extension/README.md`.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use oxihaul_engine::{Config, Download, Engine, Settings, State};
use oxihaul_protocol::{Answer, EXTENSION, Request, read, write};
use oxihaul_test_server::{Behaviour, TestServer};
use serde_json::{Value, json};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(30);
/// Not the real name, so the user's own Firefox never sees this.
const BRIDGE: &str = "oxihaul_test";

fn wait<T>(what: &str, mut find: impl FnMut() -> Option<T>) -> T {
    let give_up = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = find() {
            return found;
        }
        assert!(Instant::now() < give_up, "waited in vain: {what}");
        sleep(Duration::from_millis(5));
    }
}

fn program() -> PathBuf {
    if let Some(path) = env::var_os("OXIHAUL_FIREFOX") {
        return path.into();
    }
    let windows = env::var_os("ProgramFiles").unwrap_or_default();
    [
        Path::new(&windows).join("Mozilla Firefox/firefox.exe"),
        "/Applications/Firefox.app/Contents/MacOS/firefox".into(),
        "/usr/bin/firefox".into(),
    ]
    .into_iter()
    .find(|path| path.exists())
    .expect("set OXIHAUL_FIREFOX to the program")
}

/// Firefox, controlled through Marionette, which is built into it.
struct Firefox {
    child: Child,
    line: BufReader<TcpStream>,
    count: u32,
}

impl Firefox {
    fn start(test: &Setup) -> Self {
        let profile = test.dir.path().join("profile");
        let port = profile.join("MarionetteActivePort");
        let child = Command::new(program())
            .args(["--marionette", "--headless", "--no-remote"])
            .args(["--wait-for-browser", "--profile"])
            .arg(&profile)
            .env("OXIHAUL_DATA_DIR", test.data_dir())
            .env("OXIHAUL_NO_NOTIFICATIONS", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let port: u16 = wait("Firefox", || {
            fs::read_to_string(&port).ok()?.trim().parse().ok()
        });
        let line = wait("Marionette", || {
            TcpStream::connect(("127.0.0.1", port)).ok()
        });
        line.set_read_timeout(Some(PATIENCE)).unwrap();
        let mut firefox = Self {
            child,
            line: BufReader::new(line),
            count: 0,
        };
        firefox.receive();
        let options = json!({"capabilities": {"alwaysMatch": {"pageLoadStrategy": "none"}}});
        firefox.ask("WebDriver:NewSession", options);
        firefox
    }

    fn receive(&mut self) -> Value {
        let mut length = Vec::new();
        self.line.read_until(b':', &mut length).unwrap();
        length.pop();
        let length = String::from_utf8(length).unwrap().parse().unwrap();
        let mut text = vec![0; length];
        self.line.read_exact(&mut text).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    fn ask(&mut self, command: &str, options: Value) -> Value {
        self.count += 1;
        let text = json!([0, self.count, command, options]).to_string();
        let line = self.line.get_mut();
        write!(line, "{}:{text}", text.len()).unwrap();
        let mut answer = self.receive();
        assert_eq!(answer[2], Value::Null, "{command}");
        answer[3].take()
    }

    fn run(&mut self, script: &str) -> Value {
        let options = json!({"script": script, "args": []});
        self.ask("WebDriver:ExecuteScript", options)["value"].take()
    }

    fn go(&mut self, url: &str) {
        self.ask("WebDriver:Navigate", json!({"url": url}));
        wait("the page", || {
            let here = self.run("return document.readyState == 'complete' && location.href");
            (here.as_str() == Some(url)).then_some(())
        });
    }

    fn find(&mut self, id: &str) -> Value {
        let how = json!({"using": "css selector", "value": format!("#{id}")});
        let found = self.ask("WebDriver:FindElement", how);
        found["value"].clone()
    }

    fn click(&mut self, id: &str) {
        self.click_with(id, None);
    }

    /// Uses the mouse, and holds a key meanwhile. Marionette's own command for
    /// clicking waits up to five seconds for the page to change.
    fn click_with(&mut self, id: &str, key: Option<char>) {
        let element = self.find(id);
        let wait = json!({"type": "pause"});
        let mut actions = vec![json!(
            {"type": "pointer", "id": "mouse", "actions": [
                wait,
                {"type": "pointerMove", "x": 0, "y": 0, "origin": element},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerUp", "button": 0},
            ]}
        )];
        if let Some(key) = key {
            actions.push(json!(
                {"type": "key", "id": "keys", "actions": [
                    {"type": "keyDown", "value": key}, wait, wait, wait, wait,
                    {"type": "keyUp", "value": key},
                ]}
            ));
        }
        self.ask("WebDriver:PerformActions", json!({"actions": actions}));
    }

    fn tabs(&mut self) -> usize {
        let tabs = self.ask("WebDriver:GetWindowHandles", json!({}));
        tabs.as_array().unwrap().len()
    }

    fn quit(mut self) {
        self.ask("Marionette:Quit", json!({"flags": ["eForceQuit"]}));
        wait("Firefox to close", || self.child.try_wait().unwrap());
    }
}

impl Drop for Firefox {
    fn drop(&mut self) {
        // Only matters after a failed test.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Setup {
    server: TestServer,
    engine: Engine,
    /// Last, because the database must be closed before it can be deleted.
    dir: TempDir,
}

impl Setup {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let test = Self {
            server: TestServer::start().await,
            engine: Engine::open(Config::new(dir.path().join("data"))).unwrap(),
            dir,
        };
        let settings = Settings {
            folder: Some(test.dir.path().join("oxihaul")),
            start_without_asking: true,
            ..Settings::default()
        };
        test.engine.save_settings(settings).await.unwrap();
        let profile = test.dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(test.dir.path().join("firefox")).unwrap();
        let folder = json!(test.dir.path().join("firefox"));
        let prefs = format!(
            "user_pref('marionette.port', 0);
             user_pref('browser.download.folderList', 2);
             user_pref('browser.download.dir', {folder});
             user_pref('browser.download.useDownloadDir', true);
             user_pref('browser.download.always_ask_before_handling_new_types', false);"
        );
        fs::write(profile.join("user.js"), prefs).unwrap();

        // The same extension, except for the name of the bridge.
        let original = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension");
        fs::create_dir_all(test.extension()).unwrap();
        for entry in fs::read_dir(original).unwrap() {
            let path = entry.unwrap().path();
            let text = fs::read_to_string(&path).unwrap();
            let text = text.replace("\"oxihaul\"", &format!("\"{BRIDGE}\""));
            let name = path.file_name().unwrap();
            fs::write(test.extension().join(name), text).unwrap();
        }
        let app = Path::new(env!("CARGO_BIN_EXE_oxihaul"));
        let name = app.file_name().unwrap().to_str().unwrap();
        let bridge = app.with_file_name(name.replace("oxihaul", "oxihaul-bridge"));
        assert!(bridge.exists(), "run `cargo build --workspace` first");
        let manifest = json!({
            "name": BRIDGE,
            "description": "Test",
            "path": bridge,
            "type": "stdio",
            "allowed_extensions": [EXTENSION],
        });
        oxihaul_platform::register_bridge(BRIDGE, &manifest.to_string(), &test.data_dir()).unwrap();
        test
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn extension(&self) -> PathBuf {
        self.dir.path().join("extension")
    }

    /// Whether a file has arrived in one of the two folders, with all its bytes.
    fn has(&self, folder: &str, name: &str, file: &Behaviour) -> bool {
        let path = self.dir.path().join(folder).join(name);
        fs::read(path).is_ok_and(|data| data == file.read(0, file.size as usize))
    }

    /// Waits for a file in one folder, and checks that the other has none.
    fn arrives(&self, folder: &str, name: &str, file: &Behaviour) {
        wait(&format!("{name} in {folder}"), || {
            self.has(folder, name, file).then_some(())
        });
        let other = if folder == "firefox" {
            "oxihaul"
        } else {
            "firefox"
        };
        let stray = self.dir.path().join(other).join(name);
        assert!(!stray.exists(), "{name} is in both folders");
        println!("{name}: {folder}");
    }

    async fn downloads(&self) -> Vec<Download> {
        self.engine.list().await.unwrap()
    }

    fn app_runs(&self) -> bool {
        oxihaul_platform::connect(&self.data_dir()).is_ok()
    }

    fn quit_app(&self) {
        if let Ok(mut app) = oxihaul_platform::connect(&self.data_dir()) {
            let _ = write(&mut app, &Request::Quit);
            let _ = read::<Answer>(&mut app);
            drop(app);
            // It holds this lock until its very end.
            let lock = fs::File::open(self.data_dir().join("app.lock")).unwrap();
            wait("Oxihaul to end", || lock.try_lock().ok());
        }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = oxihaul_platform::unregister_bridge(BRIDGE);
        if !std::thread::panicking() || self.app_runs() {
            self.quit_app();
        }
    }
}

fn attachment(name: &str, seed: u64) -> Behaviour {
    Behaviour {
        seed,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: Some("application/octet-stream".into()),
        ..Behaviour::new(200_000)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox"]
async fn downloads_go_where_they_should() {
    let test = Setup::new().await;
    let elsewhere = TestServer::start().await;
    let server = &test.server;

    let plain = Behaviour {
        content_disposition: None,
        needs_cookie: Some("session=5ecret".into()),
        ..attachment("", 1)
    };
    server.add("/plain.bin", plain.clone());
    let tab = attachment("tab.zip", 2);
    server.add("/tab", tab.clone());
    let named = attachment("named.zip", 3);
    server.add("/named", named.clone());
    let unnamed = Behaviour {
        content_disposition: None,
        ..attachment("", 13)
    };
    server.add("/unnamed", unnamed.clone());
    let frame = attachment("frame.zip", 4);
    server.add("/frame", frame.clone());
    let form = attachment("form.zip", 5);
    server.add("/form", form.clone());
    let alt = attachment("alt.zip", 6);
    server.add("/alt", alt.clone());
    let once = Behaviour {
        requests_left: Some(1),
        ..attachment("once.zip", 7)
    };
    server.add("/once", once.clone());
    let away = attachment("away.zip", 8);
    // Another name for this computer is another site.
    let target = elsewhere.add("/away", away.clone());
    let target = target.replace("127.0.0.1", "localhost");
    server.add(
        "/go",
        Behaviour {
            redirect: Some(target),
            ..Behaviour::new(0)
        },
    );
    let private = attachment("private.zip", 9);
    server.add("/private", private.clone());
    let silent = attachment("silent.zip", 10);
    server.add("/silent", silent.clone());
    let missing = attachment("missing.zip", 11);
    server.add("/missing", missing.clone());
    let slow = Behaviour {
        speed: Some(100_000),
        size: 5_000_000,
        ..attachment("slow.zip", 12)
    };
    server.add("/slow", slow.clone());
    for (path, seed) in [("/fast1", 21), ("/fast2", 22), ("/fast3", 23)] {
        server.add(path, attachment(&format!("{}.zip", &path[1..]), seed));
    }

    let page = Behaviour {
        set_cookie: Some("session=5ecret; HttpOnly".into()),
        ..Behaviour::page(
            "<title>Page</title><p>
             <a id=plain href=/plain.bin>plain</a>
             <a id=tab href=/tab target=_blank>tab</a>
             <a id=named href=/named download=other.zip>named</a>
             <a id=unnamed href=/unnamed download='from page.zip'>unnamed</a>
             <a id=frame href=/frame target=inside>frame</a>
             <a id=alt href=/alt>alt</a>
             <a id=once href=/once>once</a>
             <a id=go href=/go>go</a>
             <a id=private href=/private>private</a>
             <a id=silent href=/silent>silent</a>
             <a id=missing href=/missing>missing</a>
             <a id=slow href=/slow>slow</a>
             <a id=fast1 href=/fast1>1</a>
             <a id=fast2 href=/fast2 target=_blank>2</a>
             <a id=fast3 href=/fast3>3</a>
             <a id=data href='data:application/zip;base64,QUJD' download=data.zip>data</a>
             <a id=blob download=blob.zip>blob</a>
             <form method=post action=/form><button id=form>form</button></form>
             <iframe name=inside></iframe>
             <script>blob.href = URL.createObjectURL(new Blob(['ABC']))</script>",
        )
    };
    let page = server.add("/page", page);

    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    firefox.go(&page);
    let here = |firefox: &mut Firefox| {
        assert_eq!(firefox.run("return document.title"), "Page");
        assert_eq!(firefox.tabs(), 1);
    };

    // The app isn't running, so the bridge starts it.
    assert!(!test.app_runs());
    let start = Instant::now();
    firefox.click("plain");
    test.arrives("oxihaul", "plain.bin", &plain);
    println!("with starting the app: {:?}", start.elapsed());
    here(&mut firefox);
    let requests = server.stats("/plain.bin").requests;
    let (theirs, ours) = (&requests[0].headers, &requests[1].headers);
    for name in ["cookie", "referer", "user-agent"] {
        assert_eq!(theirs[name], ours[name], "{name}");
    }

    // From the click until the server hears from Oxihaul.
    for name in ["fast1", "fast2", "fast3"] {
        let path = format!("/{name}");
        let start = Instant::now();
        firefox.click(name);
        wait(name, || {
            (server.stats(&path).requests.len() >= 2 && server.stats(&path).bytes_sent > 0)
                .then_some(())
        });
        let elapsed = start.elapsed();
        println!("{name} after {elapsed:?}");
        assert!(elapsed < Duration::from_secs(1), "{name} took {elapsed:?}");
        let file = server.behaviour(&path);
        test.arrives("oxihaul", &format!("{name}.zip"), &file);
    }

    firefox.click("tab");
    test.arrives("oxihaul", "tab.zip", &tab);
    wait("the blank tab to close", || {
        (firefox.tabs() == 1).then_some(())
    });
    here(&mut firefox);

    firefox.click("frame");
    test.arrives("oxihaul", "frame.zip", &frame);
    here(&mut firefox);

    firefox.click("go");
    test.arrives("oxihaul", "away.zip", &away);
    let requests = elsewhere.stats("/away").requests;
    assert!(requests.len() >= 2);
    for request in requests {
        assert!(!request.headers.contains_key("cookie"), "{request:?}");
    }

    // The server's own name comes first, then the page's.
    firefox.click("named");
    test.arrives("oxihaul", "named.zip", &named);
    firefox.click("unnamed");
    test.arrives("oxihaul", "from page.zip", &unnamed);

    // These stay with Firefox.
    let before = test.downloads().await.len();
    let abc = Behaviour::page("ABC");
    for (id, name, file) in [
        ("data", "data.zip", &abc),
        ("blob", "blob.zip", &abc),
        ("form", "form.zip", &form),
        // Oxihaul asks too, but the link worked only once.
        ("once", "once.zip", &once),
    ] {
        firefox.click(id);
        test.arrives("firefox", name, file);
        here(&mut firefox);
    }
    assert_eq!(server.stats("/form").requests.len(), 1);
    firefox.click_with("alt", Some('\u{E00A}'));
    test.arrives("firefox", "alt.zip", &alt);
    assert_eq!(server.stats("/alt").requests.len(), 1);

    let main = firefox.ask("WebDriver:GetWindowHandle", json!({}));
    let window = firefox.ask(
        "WebDriver:NewWindow",
        json!({"type": "window", "private": true}),
    );
    firefox.ask(
        "WebDriver:SwitchToWindow",
        json!({"handle": window["handle"]}),
    );
    firefox.go(&page);
    firefox.click("private");
    test.arrives("firefox", "private.zip", &private);
    assert_eq!(server.stats("/private").requests.len(), 1);
    firefox.ask("WebDriver:CloseWindow", json!({}));
    firefox.ask("WebDriver:SwitchToWindow", json!({"handle": main["value"]}));
    assert_eq!(test.downloads().await.len(), before, "nothing new");

    // An app that never answers.
    test.quit_app();
    let hanging = wait("the channel", || {
        oxihaul_platform::listen(&test.data_dir()).ok()
    });
    let start = Instant::now();
    firefox.click("silent");
    let connection = hanging.accept().unwrap();
    test.arrives("firefox", "silent.zip", &silent);
    println!("gave up after {:?}", start.elapsed());
    drop((connection, hanging));

    // Closing Firefox leaves the app and its downloads alone.
    firefox.click("slow");
    wait("slow", || {
        (server.stats("/slow").requests.len() > 1).then_some(())
    });
    let started = Instant::now();
    while !test
        .downloads()
        .await
        .iter()
        .any(|one| one.state == State::Downloading)
    {
        assert!(started.elapsed() < PATIENCE);
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_secs(1));

    // Without a bridge at all.
    oxihaul_platform::unregister_bridge(BRIDGE).unwrap();
    firefox.click("missing");
    test.arrives("firefox", "missing.zip", &missing);

    firefox.quit();
    sleep(Duration::from_secs(1));
    assert!(test.app_runs(), "it closed together with Firefox");
    server.change("/slow", |file| file.speed = None);
    test.arrives("oxihaul", "slow.zip", &slow);
}

/// Set `OXIHAUL_TEST_LINK` to a file on a real site.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox and the internet"]
async fn a_download_from_a_real_site() {
    let link = env::var("OXIHAUL_TEST_LINK").expect("set OXIHAUL_TEST_LINK");
    let test = Setup::new().await;
    let page = Behaviour::page(format!("<title>Page</title><a id=a href='{link}'>a</a>"));
    let page = test.server.add("/page", page);
    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    firefox.go(&page);
    firefox.click("a");
    let start = Instant::now();
    let done = loop {
        let downloads = test.downloads().await;
        if let Some(done) = downloads.into_iter().find(|one| one.state == State::Done) {
            break done;
        }
        assert!(start.elapsed() < PATIENCE, "Oxihaul didn't get it");
        sleep(Duration::from_millis(100));
    };
    println!("{:?}, {:?} bytes", done.file_name, done.size);
    let files = fs::read_dir(test.dir.path().join("firefox")).unwrap();
    assert_eq!(files.count(), 0, "Firefox has it too");
    if let Ok(copy) = env::var("OXIHAUL_TEST_COPY") {
        fs::copy(done.path().unwrap(), copy).unwrap();
    }
    firefox.quit();
}
