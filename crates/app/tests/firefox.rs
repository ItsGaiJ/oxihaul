//! Clicks links in a real Firefox, with the real extension, bridge and app.
//!
//! Firefox runs without a window, with an empty profile and a registration of
//! its own, so nothing of the user's is touched.
//!
//! Build everything first, then run these one at a time:
//!
//! ```text
//! cargo build --workspace
//! cargo test -p oxihaul-app --test firefox -- --ignored downloads_go
//! ```
//!
//! - `downloads_go`: what Oxihaul catches, and what stays with Firefox
//! - `the_button`: the menu on videos, with a stand-in for yt-dlp
//! - `the_menu`: files on the five pages in `crates/grabber/tests/pages`
//! - `the_pieces`: players that load a video piece by piece
//! - `the_popup`: the toolbar button, and downloads from the menu of a link
//! - `real_site`: one file from the internet, whose link is in
//!   `OXIHAUL_TEST_LINK`
//!
//! Set `OXIHAUL_FIREFOX` to the program if Firefox isn't in its usual place.
//!
//! To try the extension by hand, start `target/debug/oxihaul` once, which tells
//! Firefox where the bridge is. Then open `about:debugging#/runtime/this-firefox`,
//! choose "Load Temporary Add-on…" and pick `extension/manifest.json`. Firefox
//! forgets it when it closes.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use oxihaul_engine::{Config, Download, Engine, Settings, State};
use oxihaul_media::Helper;
use oxihaul_protocol::{Answer, EXTENSION, Request, VERSION, read, write};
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
            // For the menu, which isn't part of a page.
            .env("MOZ_REMOTE_ALLOW_SYSTEM_ACCESS", "1")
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

    /// Moves the mouse to a place in the page, and clicks there if asked to.
    fn point(&mut self, x: i32, y: i32, click: bool) {
        let mut steps = vec![json!({"type": "pointerMove", "x": x, "y": y, "duration": 50})];
        if click {
            steps.push(json!({"type": "pointerDown", "button": 0}));
            steps.push(json!({"type": "pointerUp", "button": 0}));
        }
        let mouse = json!({"type": "pointer", "id": "mouse", "actions": steps});
        self.ask("WebDriver:PerformActions", json!({"actions": [mouse]}));
    }

    /// Opens the menu of an element with the right button, and chooses a line.
    fn choose(&mut self, id: &str, line: &str) {
        let element = self.find(id);
        let mouse = json!({"type": "pointer", "id": "mouse", "actions": [
            {"type": "pointerMove", "x": 0, "y": 0, "origin": element},
            {"type": "pointerDown", "button": 2},
            {"type": "pointerUp", "button": 2},
        ]});
        self.ask("WebDriver:PerformActions", json!({"actions": [mouse]}));
        self.ask("Marionette:SetContext", json!({"value": "chrome"}));
        let script = format!(
            "const menu = document.getElementById('contentAreaContextMenu');
             if (menu.state != 'open') return false;
             const line = menu.querySelector('[id$=\"-menuitem-_{line}\"]');
             if (!line || line.hidden) return [...menu.children].filter(
               one => !one.hidden).map(one => one.id).join(' ');
             const popup = line.parentNode;
             if (popup != menu && popup.state != 'open') {{
               if (popup.state == 'closed') popup.parentNode.openMenu(true);
               return false;
             }}
             popup.activateItem(line);
             return true;"
        );
        wait("the menu", || match self.run(&script) {
            Value::Bool(done) => done.then_some(()),
            other => panic!("{line} isn't in the menu: {other}"),
        });
        self.ask("Marionette:SetContext", json!({"value": "content"}));
    }

    /// Opens the window of the toolbar button.
    fn open_popup(&mut self) {
        self.ask("Marionette:SetContext", json!({"value": "chrome"}));
        let button = "return document.getElementById('oxihaul_itsgaij-BAP')?.click() ?? true";
        self.run(button);
        self.ask("Marionette:SetContext", json!({"value": "content"}));
        wait("the window of the button", || {
            let ready = "document.getElementById('state').textContent != ''";
            (self.in_popup(ready) == json!(true)).then_some(())
        });
    }

    /// Runs a line in that window, which isn't a page that Marionette knows. Gives
    /// nothing while it isn't open.
    fn in_popup(&mut self, line: &str) -> Value {
        self.ask("Marionette:SetContext", json!({"value": "chrome"}));
        let script = format!(
            "const popup = document.querySelector('.webextension-popup-browser');
             if (!popup?.messageManager) return null;
             return new Promise((resolve) => {{
               const name = 'test:' + Math.random();
               const done = (value) => {{
                 clearTimeout(late);
                 resolve(value);
               }};
               const late = setTimeout(done, 1000, null);
               popup.messageManager.addMessageListener(name, (one) => done(one.data));
               const code = `
                 const {{ document }} = content;
                 let value = null;
                 try {{ value = {line} }} catch {{}}
                 sendAsyncMessage('${{name}}', value ?? null);`;
               popup.messageManager.loadFrameScript(
                 'data:,' + encodeURIComponent(code), false);
             }});",
        );
        let value = self.run(&script);
        self.ask("Marionette:SetContext", json!({"value": "content"}));
        value
    }

    /// Saves what that window looks like, if someone wants to see it.
    fn popup_picture(&mut self, name: &str) {
        let Some(folder) = env::var_os("OXIHAUL_TEST_PICTURES") else {
            return;
        };
        self.ask("Marionette:SetContext", json!({"value": "chrome"}));
        let picture = self.run(
            "const popup = document.querySelector('.webextension-popup-browser');
             return popup.browsingContext.currentWindowGlobal
               .drawSnapshot(null, 2, 'white').then((picture) => {
                 const canvas = document.createElementNS(
                   'http://www.w3.org/1999/xhtml', 'canvas');
                 canvas.width = picture.width;
                 canvas.height = picture.height;
                 canvas.getContext('2d').drawImage(picture, 0, 0);
                 return canvas.toDataURL().split(',')[1];
               });",
        );
        self.ask("Marionette:SetContext", json!({"value": "content"}));
        let file = Path::new(&folder).join(format!("{name}.base64"));
        fs::write(file, picture.as_str().unwrap()).unwrap();
    }

    /// Saves what the page looks like, if someone wants to see it.
    fn picture(&mut self, name: &str) {
        if let Some(folder) = env::var_os("OXIHAUL_TEST_PICTURES") {
            let options = json!({"full": false, "hash": false});
            let picture = self.ask("WebDriver:TakeScreenshot", options);
            let file = Path::new(&folder).join(format!("{name}.base64"));
            fs::write(file, picture["value"].as_str().unwrap()).unwrap();
        }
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
        copy_extension(&original, &test.extension());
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
        let folder = self.dir.path().join(folder);
        // On Windows, nobody can put a finished file in its place while it is open
        // here. So it is only opened once the list says that it is complete.
        let listed = fs::read_dir(&folder).into_iter().flatten().flatten();
        let mut listed = listed.filter(|one| one.file_name() == name);
        listed.any(|one| one.metadata().is_ok_and(|data| data.len() == file.size))
            && fs::read(folder.join(name))
                .is_ok_and(|data| data == file.read(0, file.size as usize))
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

fn copy_extension(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_extension(&path, &target);
        } else {
            let text = fs::read_to_string(&path).unwrap();
            let text = text.replace("\"oxihaul\"", &format!("\"{BRIDGE}\""));
            fs::write(target, text).unwrap();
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

/// Points at a video, waits for the menu, and clicks in it. Nothing in the page
/// can look into the menu, so this goes by its places on the screen. Set
/// `OXIHAUL_TEST_PICTURES` to a folder to see them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox"]
async fn the_button_on_a_video_downloads_it() {
    let test = Setup::new().await;
    let server = &test.server;
    oxihaul_stand_in::install(&test.data_dir(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let link = |name: &str| server.url(name);
    // The stand-in reads the same page that Firefox shows, so it's JSON inside
    // and a page for the browser: the video comes from a frame around it.
    let formats = json!({"title": "Clip", "duration": 10, "formats": [
        {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 1080,
         "fps": 60, "filesize": 3_000_000, "protocol": "https", "url": link("/v")},
        {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128,
         "filesize": 100_000, "protocol": "https", "url": link("/a")},
    ]});
    let video = Behaviour::new(3_000_000);
    server.add("/v", video.clone());
    server.add("/a", Behaviour::new(100_000));
    let media = server.add("/media", Behaviour::page(formats.to_string()));
    let page = format!(
        "<title>Page</title>
         <meta http-equiv=Content-Security-Policy content=\"style-src 'nonce-a'\">
         <style nonce=a>body {{ margin: 40px 0 0; background: #888 }}
         video {{ display: block; width: 640px; height: 400px; background: #345 }}
         #own {{ position: absolute; top: 40px; left: 580px; width: 60px; height: 40px }}</style>
         <video src='{media}'></video>
         <button id=own>Own</button>
         <script>
         seen = [];
         for (const type of ['click', 'pointerdown', 'mousedown', 'keydown'])
           addEventListener(type, () => seen.push(type), true);
         </script>"
    );
    let page = server.add("/page", Behaviour::page(page));
    // A player that fills its frame. The page around it has a menu above it.
    let player = format!(
        "<style>body {{ margin: 0 }} video {{ width: 100%; height: 100vh; display: block }}</style>
         <video src='{media}'></video>"
    );
    let player = server.add("/player", Behaviour::page(player));
    let around = format!(
        "<title>Around</title>
         <style>body {{ margin: 0; background: #888 }}
         a {{ display: block; height: 40px; margin-left: 500px; width: 140px; background: #fff }}
         iframe {{ display: block; width: 640px; height: 400px; border: 0 }}</style>
         <a href='#clicked'>Menu</a>
         <iframe src='{player}'></iframe>"
    );
    // Another site, as such players are.
    let around = server
        .add("/around", Behaviour::page(around))
        .replace("127.0.0.1", "localhost");

    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    firefox.go(&page);
    // The button is above the right end of the video, and the menu under it.
    let button = (640 - 12, 40 - 2 - 12);
    firefox.point(300, 200, false);
    sleep(Duration::from_millis(300));
    firefox.picture("button");
    // The player's own button still works.
    firefox.point(610, 60, true);
    wait("the player's button", || {
        (firefox.run("return seen.includes('click')") == true).then_some(())
    });
    firefox.run("seen = []");
    let hosts = "return document.documentElement.lastElementChild.shadowRoot";
    assert_eq!(
        firefox.run(hosts),
        Value::Null,
        "the page can't look inside"
    );
    firefox.point(button.0, button.1, false);
    wait("the formats", || {
        (server.stats("/media").requests.iter())
            .any(|request| !request.headers.contains_key("user-agent"))
            .then_some(())
    });
    sleep(Duration::from_secs(2));
    firefox.picture("menu");
    // Clicks made by a script don't count.
    firefox.run("document.documentElement.lastElementChild.click()");
    assert!(test.downloads().await.is_empty());
    // The first line under the title of the group.
    firefox.point(560, 40 - 2 + 4 + 4 + 22 + 12, true);
    let made = test.dir.path().join("oxihaul").join("Clip.mp4");
    wait("the video", || made.exists().then_some(()));
    firefox.picture("started");
    let data = fs::read(&made).unwrap();
    assert!(data[..3_000_000] == video.read(0, 3_000_000)[..]);
    assert_eq!(data.len(), 3_100_000);
    assert_eq!(test.downloads().await.len(), 1);
    let files = fs::read_dir(made.parent().unwrap()).unwrap();
    assert_eq!(files.count(), 1, "something else is left");

    // Outside its frame too, and not on the menu above that.
    firefox.go(&around);
    firefox.point(300, 200, false);
    sleep(Duration::from_millis(500));
    firefox.picture("frame-button");
    firefox.point(640 + 2 + 12, 40 + 12, false);
    sleep(Duration::from_secs(2));
    firefox.picture("frame-menu");
    firefox.point(560, 40 + 24 + 4 + 4 + 22 + 12, true);
    let second = made.with_file_name("Clip (1).mp4");
    wait("the video in a frame", || second.exists().then_some(()));
    let from = |one: &Download| one.page_url.as_deref() == Some(player.as_str());
    assert!(test.downloads().await.iter().any(from), "another video");
    firefox.quit();
}

/// Uses the window of the toolbar button, and downloads by the menu of a link.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox"]
async fn the_popup_decides_what_is_caught() {
    let test = Setup::new().await;
    let elsewhere = TestServer::start().await;
    let server = &test.server;
    oxihaul_stand_in::install(&test.data_dir(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let mut links = String::new();
    let mut offer = |on: &TestServer, name: &str, seed| {
        let file = attachment(&format!("{name}.zip"), seed);
        let link = on.add(&format!("/{name}"), file.clone());
        // Another name for this computer is another site.
        let link = link.replace(
            "127.0.0.1",
            if seed < 10 { "127.0.0.1" } else { "localhost" },
        );
        links += &format!("<p><a id={name} href='{link}'>{name}</a></p>");
        file
    };
    let first = offer(server, "first", 1);
    let off = offer(server, "off", 2);
    let chosen = offer(server, "chosen", 3);
    let left = offer(&elsewhere, "left", 11);
    let picked = offer(&elsewhere, "picked", 12);
    let again = offer(&elsewhere, "again", 13);
    let picture = Behaviour {
        needs_cookie: Some("session=5ecret".into()),
        ..attachment("picture.png", 4)
    };
    server.add("/picture.png", picture.clone());
    let page = Behaviour {
        set_cookie: Some("session=5ecret; Path=/; HttpOnly".into()),
        ..Behaviour::page(format!(
            "<title>Page</title>{links}
             <img id=picture src=/picture.png width=100 height=50 alt=picture>"
        ))
    };
    let page = server.add("/page", page);
    let formats = json!({"title": "Clip", "duration": 10, "formats": [
        {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 1080,
         "filesize": 300_000, "protocol": "https", "url": server.add("/v", Behaviour::new(300_000))},
        {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128,
         "filesize": 100_000, "protocol": "https", "url": server.add("/a", Behaviour::new(100_000))},
    ]});
    let clip = server.add("/clip", Behaviour::page(formats.to_string()));

    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    let click = |firefox: &mut Firefox, id: &str| {
        firefox.in_popup(&format!("document.getElementById('{id}').click()"));
    };
    let close = |firefox: &mut Firefox| {
        firefox.in_popup("content.close()");
        wait("the window to close", || {
            (firefox.in_popup("1") == Value::Null).then_some(())
        });
    };
    let says = |firefox: &mut Firefox, id: &str, text: &str| {
        let line = format!("document.getElementById('{id}').textContent");
        wait(text, || (firefox.in_popup(&line) == text).then_some(()));
    };

    let site_is = |firefox: &mut Firefox, on: &str| {
        let line = "document.getElementById('site').ariaChecked";
        wait("the site", || (firefox.in_popup(line) == on).then_some(()));
    };

    // Not a page on the web, so there is nothing to do with it.
    firefox.open_popup();
    let shown = "[...document.querySelectorAll('button')].filter(
        (one) => one.checkVisibility()).map((one) => one.id).join(' ')";
    assert_eq!(firefox.in_popup(shown), "catch open");
    close(&mut firefox);

    // An older Oxihaul is running.
    firefox.go(&page);
    let old = oxihaul_platform::listen(&test.data_dir()).unwrap();
    firefox.open_popup();
    let mut asked = old.accept().unwrap();
    assert_eq!(read::<Request>(&mut asked).unwrap(), Request::Knock);
    write(&mut asked, &Answer::Hello { version: 1 }).unwrap();
    let update = "This extension needs another version of Oxihaul. Update both.";
    says(&mut firefox, "where", update);
    close(&mut firefox);
    drop(asked);

    // Without the programs for video, the menu only leads to Oxihaul.
    let app = std::thread::spawn(move || {
        loop {
            let mut asked = old.accept().unwrap();
            let answer = match read(&mut asked).unwrap() {
                Request::Site(_) => Answer::Site {
                    site: "127.0.0.1".into(),
                    left: false,
                },
                Request::ListFormats(_) => Answer::NeedsHelpers,
                Request::SetUpVideo => {
                    write(&mut asked, &Answer::Done).unwrap();
                    return;
                }
                _ => Answer::Hello { version: VERSION },
            };
            write(&mut asked, &answer).unwrap();
        }
    });
    firefox.open_popup();
    site_is(&mut firefox, "true");
    click(&mut firefox, "video");
    let needed = "Oxihaul needs two free programs for videos. You get them in Oxihaul, only once.";
    says(&mut firefox, "formats", &format!("{needed}Open Oxihaul"));
    firefox.popup_picture("popup-needed");
    firefox.in_popup("document.querySelector('#formats .main').click()");
    let go_on = "Get the programs in Oxihaul, then come back to this video.";
    says(&mut firefox, "formats", go_on);
    app.join().unwrap();
    close(&mut firefox);

    // Looking doesn't start Oxihaul, but a click on the site does.
    firefox.open_popup();
    says(
        &mut firefox,
        "where",
        "Oxihaul isn't running. Click to start it.",
    );
    firefox.popup_picture("popup-asleep");
    assert!(!test.app_runs());
    click(&mut firefox, "site");
    says(&mut firefox, "where", "127.0.0.1");
    says(&mut firefox, "state", "On");
    assert_eq!(firefox.in_popup(shown), "catch site video scan open");
    firefox.popup_picture("popup-on");
    close(&mut firefox);
    firefox.click("first");
    test.arrives("oxihaul", "first.zip", &first);

    // Nothing is caught, except what someone chooses in the menu.
    firefox.open_popup();
    site_is(&mut firefox, "true");
    click(&mut firefox, "catch");
    says(&mut firefox, "state", "Off");
    firefox.popup_picture("popup-off");
    close(&mut firefox);
    firefox.ask("Marionette:SetContext", json!({"value": "chrome"}));
    let title = "return document.getElementById('oxihaul_itsgaij-BAP').getAttribute('tooltiptext')";
    let title = firefox.run(title);
    assert_eq!(title, "Oxihaul: Off");
    firefox.ask("Marionette:SetContext", json!({"value": "content"}));
    firefox.click("off");
    test.arrives("firefox", "off.zip", &off);
    assert_eq!(server.stats("/off").requests.len(), 1);
    firefox.choose("chosen", "downloadLink");
    test.arrives("oxihaul", "chosen.zip", &chosen);
    let requests = server.stats("/chosen").requests;
    for request in &requests {
        assert_eq!(request.headers["referer"], page);
        assert_eq!(request.headers["cookie"], "session=5ecret");
    }

    // One site stays with Firefox, also for files from another one.
    firefox.open_popup();
    says(&mut firefox, "state", "Off");
    click(&mut firefox, "catch");
    site_is(&mut firefox, "true");
    click(&mut firefox, "site");
    says(&mut firefox, "state", "Off on this site");
    let start = Instant::now();
    while test.engine.site_rules().await.unwrap().is_empty() {
        assert!(start.elapsed() < PATIENCE, "no rule");
        sleep(Duration::from_millis(20));
    }
    close(&mut firefox);
    firefox.click("left");
    test.arrives("firefox", "left.zip", &left);
    assert_eq!(elsewhere.stats("/left").requests.len(), 1);
    // The rule doesn't count for what someone chooses.
    firefox.choose("picked", "downloadLink");
    test.arrives("oxihaul", "picked.zip", &picked);
    for request in elsewhere.stats("/picked").requests {
        assert_eq!(request.headers["referer"], server.url("/"));
        assert!(!request.headers.contains_key("cookie"), "{request:?}");
    }
    firefox.choose("picture", "downloadImage");
    test.arrives("oxihaul", "picture.png", &picture);

    // Firefox remembers the rule only through Oxihaul.
    firefox.open_popup();
    says(&mut firefox, "state", "Off on this site");
    click(&mut firefox, "site");
    says(&mut firefox, "state", "On");
    let start = Instant::now();
    while !test.engine.site_rules().await.unwrap().is_empty() {
        assert!(start.elapsed() < PATIENCE, "the rule is still there");
        sleep(Duration::from_millis(20));
    }
    close(&mut firefox);
    firefox.click("again");
    test.arrives("oxihaul", "again.zip", &again);

    // The other buttons close the window, and go on without it.
    let gone = |firefox: &mut Firefox| {
        wait("the window to close by itself", || {
            (firefox.in_popup("1") == Value::Null).then_some(())
        });
    };
    firefox.open_popup();
    click(&mut firefox, "scan");
    gone(&mut firefox);
    wait("the files of the page", || {
        let mut requests = server.stats("/picture.png").requests.into_iter();
        requests.any(|one| one.method == "HEAD").then_some(())
    });
    test.quit_app();
    firefox.open_popup();
    click(&mut firefox, "open");
    gone(&mut firefox);
    wait("Oxihaul to start", || test.app_runs().then_some(()));

    // The video of a page that has no button on it.
    firefox.go(&clip);
    firefox.open_popup();
    click(&mut firefox, "video");
    wait("the formats", || {
        let lines = "document.querySelectorAll('#formats .item').length";
        (firefox.in_popup(lines).as_u64()? > 0).then_some(())
    });
    firefox.popup_picture("popup-formats");
    firefox.in_popup("document.querySelector('#formats .item').click()");
    says(&mut firefox, "formats", "Oxihaul is downloading it.");
    let made = test.dir.path().join("oxihaul").join("Clip.mp4");
    wait("the video", || made.exists().then_some(()));
    firefox.quit();
}

/// Set `OXIHAUL_TEST_LINK` to a file on a real site.
/// Players that load their videos piece by piece, so the video has no link.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox"]
async fn the_pieces_of_a_video_are_found() {
    let test = Setup::new().await;
    let server = &test.server;
    oxihaul_stand_in::install(&test.data_dir(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let player = |title: &str, above: u32, script: &str| {
        Behaviour::page(format!(
            "<title>{title}</title>
             <style>body {{ margin: {above}px 0 0; background: #888 }}
             video {{ display: block; width: 640px; height: 400px; background: #345 }}</style>
             <video id=video></video>
             <script>
             const load = async () => {{ {script} }};
             video.src = URL.createObjectURL(new MediaSource());
             loaded = load().then(() => 'yes', String);
             </script>"
        ))
    };
    let typed = |kind: &str, file: Behaviour| Behaviour {
        content_type: Some(kind.into()),
        ..file
    };

    // A player that counts seconds, with a number against old answers.
    let mut whole = Vec::new();
    for number in 0..12_u8 {
        let mut piece = vec![number; 2000];
        (piece[0], piece[188]) = (0x47, 0x47);
        whole.extend(&piece);
        let time = f64::from(number) / 5.0;
        let piece = typed("video/mp2t", Behaviour::contents(piece));
        server.add(&format!("/get?t={time}"), piece);
    }
    let seconds = "for (let n = 1; n < 5; n++)
        await (await fetch(`/get?t=${Math.round(n * 2) / 10}`)).arrayBuffer();";
    let seconds = server.add("/seconds", player("Seconds", 40, seconds));

    // One with a list of its pieces, in a frame from another site.
    let sound = Behaviour::new(100_000);
    let list = json!({"title": "list", "formats": [
        {"format_id": "a", "ext": "mp4", "height": 360, "protocol": "https",
         "url": server.add("/a", sound.clone())},
    ]});
    let list = typed(
        "application/vnd.apple.mpegurl",
        Behaviour::contents(list.to_string()),
    );
    server.add("/list", list);
    let inside = server.add(
        "/inside",
        player("Inside", 0, "await (await fetch('/list')).text();"),
    );
    let around = format!(
        "<title>Around</title><style>body {{ margin: 40px 0 0 }}
         iframe {{ display: block; width: 640px; height: 400px; border: 0 }}</style>
         <iframe src='{inside}'></iframe>"
    );
    let around = server.add("/around", Behaviour::page(around));
    let around = around.replace("127.0.0.1", "localhost");

    // And one that asks for parts of a file.
    let mut file = vec![5; 90_000];
    file[..12].copy_from_slice(b"\0\0\0\x18ftypmp42");
    server.add(
        "/file",
        typed("video/mp4", Behaviour::contents(file.clone())),
    );
    let parts = "for (const start of [0, 30000, 60000])
        await (await fetch(`/file?r=${Math.random()}`, {
          headers: { Range: `bytes=${start}-${start + 29999}` },
        })).arrayBuffer();";
    let parts = server.add("/parts", player("Parts", 40, parts));

    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    let folder = test.dir.path().join("oxihaul");
    for (page, title, data, in_frame) in [
        (seconds, "Seconds", whole, false),
        (around, "Around", sound.read(0, 100_000), true),
        (parts, "Parts", file, false),
    ] {
        firefox.go(&page);
        if !in_frame {
            wait("the player", || {
                (firefox.run("return loaded") == "yes").then_some(())
            });
        }
        sleep(Duration::from_millis(500));
        // The button is above the right end of the video.
        firefox.point(300, 200, false);
        sleep(Duration::from_millis(300));
        firefox.point(640 - 12, 40 - 2 - 12, false);
        sleep(Duration::from_secs(4));
        firefox.picture(title);
        firefox.point(560, 40 - 2 + 4 + 4 + 22 + 12, true);
        let made = folder.join(format!("{title}.mp4"));
        wait(title, || made.exists().then_some(()));
        assert!(fs::read(&made).unwrap() == data, "{title}");
    }
    firefox.quit();
}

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

/// The pages that `crates/grabber/tests/pages/README.md` is about.
const PAGES: [(&str, &str); 5] = [
    (
        include_str!("../../grabber/tests/pages/1-listing.html"),
        include_str!("../../grabber/tests/pages/1-listing.txt"),
    ),
    (
        include_str!("../../grabber/tests/pages/2-gallery.html"),
        include_str!("../../grabber/tests/pages/2-gallery.txt"),
    ),
    (
        include_str!("../../grabber/tests/pages/3-scripts.html"),
        include_str!("../../grabber/tests/pages/3-scripts.txt"),
    ),
    (
        include_str!("../../grabber/tests/pages/4-forum.html"),
        include_str!("../../grabber/tests/pages/4-forum.txt"),
    ),
    (
        include_str!("../../grabber/tests/pages/5-assets.html"),
        include_str!("../../grabber/tests/pages/5-assets.txt"),
    ),
];

/// Chooses the lines in the menu of the page, and looks at what Oxihaul then asks
/// the servers about. Firefox itself never sends `HEAD`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox"]
async fn the_menu_finds_the_files_of_a_page() {
    let test = Setup::new().await;
    let elsewhere = TestServer::start().await;
    let here = |text: &str| {
        // This one needs a name that starts with `www.`.
        let text = text.replace("www.other.test", "www.example.invalid");
        let text = text.replace("http://site.test", &test.server.url(""));
        let text = text.replace("http://other.test", &elsewhere.url(""));
        let address = |server: &TestServer| server.url("")["http://".len()..].to_owned();
        let text = text.replace("other.test", &address(&elsewhere));
        text.replace("site.test", &address(&test.server))
    };
    let again = |text: &str| {
        let link = String::from_utf8(BASE64.decode(text).unwrap()).unwrap();
        BASE64.encode(here(&link))
    };
    // The server's name for a file is its address without the question.
    let place = |link: &str| {
        let link = link.split('?').next().unwrap().to_owned();
        let own = test.server.url("");
        match link.strip_prefix(&own) {
            Some(path) => (&test.server, path.to_owned()),
            None => (&elsewhere, link[elsewhere.url("").len()..].to_owned()),
        }
    };
    let asked = |link: &str| {
        let (server, path) = place(link);
        let requests = server.stats(&path).requests;
        let ours = requests.into_iter().filter(|one| one.method == "HEAD");
        ours.collect::<Vec<_>>()
    };
    let offer = |link: &str| {
        let (server, path) = place(link);
        server.add(&path, Behaviour::new(10_000));
    };

    let mut firefox = Firefox::start(&test);
    let extension = json!({"path": test.extension(), "temporary": true});
    firefox.ask("Addon:Install", extension);
    for (number, (html, list)) in PAGES.into_iter().enumerate() {
        let mut html = html.to_owned();
        for text in [
            "aHR0cDovL290aGVyLnRlc3QvZi9zb25nLmZsYWM=",
            "aHR0cDovL3NpdGUudGVzdC9mL3NlY3JldC50YXI=",
        ] {
            html = html.replace(text, &again(text));
        }
        // What only a live page has: a link that a script makes, and a file that
        // it loads without showing it.
        // The names differ, or Firefox would take the file from its cache.
        let (made, loaded) = (
            format!("/live/made{number}.zip"),
            format!("/live/loaded{number}.mp4"),
        );
        let live = format!(
            "<h2 id=menu>Here</h2><script>
               const made = document.createElement('a');
               made.href = '{made}';
               document.body.append(made);
               fetch('{loaded}');
               </script>"
        );
        let html = here(&html) + &live;
        let links: Vec<String> = list
            .lines()
            .filter(|line| !line.starts_with('#') && !line.contains("www."))
            .map(|line| here(line.split_once(' ').unwrap().1))
            .chain([&made, &loaded].map(|path| test.server.url(path)))
            .collect();
        for link in &links {
            offer(link);
        }
        let page = Behaviour {
            set_cookie: Some("session=5ecret; Path=/; HttpOnly".into()),
            ..Behaviour::page(html)
        };
        let page = test.server.add(&format!("/dir/page{number}"), page);
        firefox.go(&page);
        wait("the page to load a file", || {
            let stats = test.server.stats(&loaded);
            (stats.bytes_sent > 0).then_some(())
        });
        sleep(Duration::from_millis(300));
        let start = Instant::now();
        firefox.choose("menu", "scanPage");
        let mut left = links.clone();
        while !left.is_empty() && start.elapsed() < PATIENCE {
            left.retain(|link| asked(link).is_empty());
            sleep(Duration::from_millis(20));
        }
        assert!(left.is_empty(), "page {}: {left:#?} not found", number + 1);
        println!("page {}: {:?}", number + 1, start.elapsed());
        for link in &links {
            for request in asked(link) {
                assert!(!request.headers.contains_key("cookie"), "{link}");
            }
        }
    }

    // Only what is selected.
    for name in ["in", "out", "behind"] {
        offer(&test.server.url(&format!("/{name}.zip")));
    }
    let page = "<p id=text>see <a href=/in.zip>this</a> file</p><a href=/out.zip>other</a>
                <p><a id=link href=/files>Files</a></p>
                <script>getSelection().selectAllChildren(text)</script>";
    let page = test.server.add("/select", Behaviour::page(page));
    let files = Behaviour {
        needs_cookie: Some("session=5ecret".into()),
        ..Behaviour::page("<a href=/behind.zip>a</a>")
    };
    test.server.add("/files", files);
    firefox.go(&page);
    firefox.choose("text", "scanSelection");
    let link = |name: &str| test.server.url(name);
    wait("the selected link", || {
        (!asked(&link("/in.zip")).is_empty()).then_some(())
    });
    sleep(Duration::from_secs(1));
    assert!(asked(&link("/out.zip")).is_empty(), "it wasn't selected");

    // The page behind a link, with the cookies that a click would send.
    firefox.run("getSelection().removeAllRanges()");
    firefox.choose("link", "scanLink");
    wait("the page behind the link", || {
        (!asked(&link("/behind.zip")).is_empty()).then_some(())
    });
    let got = &test.server.stats("/files").requests[0].headers;
    assert_eq!(got["referer"], page);
    assert!(test.downloads().await.is_empty(), "nobody chose anything");
    firefox.quit();
}
