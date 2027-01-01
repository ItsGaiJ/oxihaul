//! Downloads from a server that misbehaves on purpose.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use oxihaul_engine::{
    Category, Config, Cookies, Engine, Error, Id, NewDownload, Problem, Progress, Running,
    Settings, SiteRule, Sort, State,
};
use oxihaul_media::{Helper, Page, Recipe, Then};
use oxihaul_test_server::{Behaviour, TestServer};
use tempfile::TempDir;

const MB: u64 = 1_000_000;

struct Setup {
    server: TestServer,
    engine: Engine,
    config: Config,
    files: PathBuf,
    _dir: TempDir,
}

impl Setup {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    async fn with(change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(dir.path().join("data"));
        config.retry_delay = Duration::from_millis(20);
        change(&mut config);
        Self {
            server: TestServer::start().await,
            engine: Engine::open(config.clone()).unwrap(),
            config,
            files: dir.path().join("files"),
            _dir: dir,
        }
    }

    fn new_download(&self, path: &str, file: &Behaviour) -> NewDownload {
        NewDownload::new(self.server.add(path, file.clone()), &self.files)
    }

    async fn begin(&self, new: NewDownload) -> Running {
        let id = self.engine.add(new).await.unwrap();
        self.engine.start(id).await.unwrap()
    }

    /// Downloads a file and waits for the end.
    async fn get(&self, path: &str, file: &Behaviour) -> (Id, Progress) {
        let running = self.begin(self.new_download(path, file)).await;
        (running.id, running.ended().await)
    }

    async fn resume(&self, id: Id) -> Progress {
        self.engine.start(id).await.unwrap().ended().await
    }

    /// Downloads part of a slow file and pauses.
    async fn partial(&self, path: &str, file: &Behaviour) -> Id {
        let slow = Behaviour {
            speed: Some(MB / 4),
            ..file.clone()
        };
        let running = self.begin(self.new_download(path, &slow)).await;
        let enough = |now: &Progress| now.received > file.size / 10;
        running.progress().wait_for(enough).await.unwrap();
        self.engine.pause(running.id).await.unwrap();
        self.server.change(path, |file| file.speed = None);
        assert_eq!(running.ended().await.state, State::Paused);
        let id = self.engine.list().await.unwrap().last().unwrap().id;
        assert!(self.engine.get(id).await.unwrap().written > file.size / 10);
        id
    }

    fn check(&self, name: &str, file: &Behaviour) {
        let data = fs::read(self.files.join(name)).unwrap();
        assert_eq!(data.len() as u64, file.size);
        assert!(data == file.read(0, data.len()), "{name} is damaged");
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.files)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn assert_done(progress: &Progress) {
    assert_eq!(progress.state, State::Done, "{progress:?}");
}

fn assert_failed(progress: &Progress, problem: Problem) {
    assert_eq!(progress.state, State::Failed, "{progress:?}");
    assert_eq!(progress.problem, Some(problem), "{progress:?}");
}

#[tokio::test]
async fn one_connection() {
    let test = Setup::with(|config| config.connections = 1).await;
    let file = Behaviour::new(5 * MB + 3);
    let (id, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
    assert_eq!(test.names(), ["a.bin"]);
    let requests = test.server.stats("/a.bin").requests;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["range"], "bytes=0-");
    assert_eq!(requests[0].headers["accept-encoding"], "identity");
    let download = test.engine.get(id).await.unwrap();
    assert_eq!(download.written, file.size);
    assert!(download.finished_at.is_some());
}

#[tokio::test]
async fn looks_without_downloading() {
    let test = Setup::new().await;
    let file = Behaviour {
        content_disposition: Some("attachment; filename=\"real name.zip\"".into()),
        ..Behaviour::new(50 * MB)
    };
    let preview = test.engine.look(&test.server.add("/a", file)).await;
    let preview = preview.unwrap();
    assert_eq!(preview.file_name, "real name.zip");
    assert_eq!(preview.size, Some(50 * MB));
    assert!(test.engine.list().await.unwrap().is_empty());

    let gone = Behaviour {
        expired: Some(404),
        ..Behaviour::new(1)
    };
    let error = test.engine.look(&test.server.add("/b", gone)).await;
    let error = error.unwrap_err().to_string();
    assert_eq!(error, "The server answered 404 Not Found.");
    assert!(matches!(
        test.engine.look("file:///a").await,
        Err(Error::BadLink)
    ));
}

#[tokio::test]
async fn several_connections() {
    let test = Setup::new().await;
    let file = Behaviour {
        speed: Some(2 * MB),
        ..Behaviour::new(20 * MB + 1)
    };
    let start = Instant::now();
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
    // One connection would need ten seconds.
    assert!(start.elapsed() < Duration::from_secs(9));
    let stats = test.server.stats("/a.bin");
    assert!(
        (10..=16).contains(&stats.most_active),
        "{}",
        stats.most_active
    );
    // Splitting wastes at most a little.
    assert!(stats.bytes_sent < file.size * 13 / 10);
    let first = &stats.requests[1].headers;
    assert_eq!(first["if-range"], "\"v1\"");
}

#[tokio::test]
async fn site_rules_limit_connections() {
    let test = Setup::new().await;
    let rule = SiteRule {
        site: "http://127.0.0.1/a".into(),
        connections: Some(2),
        never_catch: false,
    };
    let saved = test.engine.save_site_rule(rule).await.unwrap();
    assert_eq!(saved.site, "127.0.0.1");
    let file = Behaviour {
        speed: Some(5 * MB),
        ..Behaviour::new(10 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    assert!(test.server.stats("/a.bin").most_active <= 3);
}

#[tokio::test]
async fn servers_without_ranges_or_sizes() {
    let test = Setup::new().await;
    let whole = Behaviour {
        ranges: false,
        ..Behaviour::new(3 * MB)
    };
    let hidden = Behaviour {
        hide_size: true,
        ..whole.clone()
    };
    let no_total = Behaviour {
        ranges: true,
        hide_total: true,
        ..whole.clone()
    };
    for (name, file) in [("whole", whole), ("hidden", hidden), ("total", no_total)] {
        let (id, done) = test.get(&format!("/{name}"), &file).await;
        assert_done(&done);
        test.check(name, &file);
        assert_eq!(test.server.stats(&format!("/{name}")).requests.len(), 1);
        let download = test.engine.get(id).await.unwrap();
        assert_eq!(download.size, Some(3 * MB));
    }
}

#[tokio::test]
async fn empty_files() {
    let test = Setup::new().await;
    for (name, ranges) in [("with", true), ("without", false)] {
        let file = Behaviour {
            ranges,
            ..Behaviour::new(0)
        };
        let (_, done) = test.get(&format!("/{name}"), &file).await;
        assert_done(&done);
        test.check(name, &file);
    }
}

#[tokio::test]
async fn dropped_connections_continue_from_the_last_byte() {
    let test = Setup::new().await;
    let file = Behaviour {
        drop_after: Some(700_001),
        ..Behaviour::new(12 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
    let sent = test.server.stats("/a.bin").bytes_sent;
    assert!(sent < file.size * 13 / 10, "{sent} bytes sent");
}

#[tokio::test]
async fn dropped_connections_without_ranges_begin_again() {
    let test = Setup::new().await;
    let file = Behaviour {
        ranges: false,
        drop_after: Some(MB),
        drops_left: 3,
        ..Behaviour::new(3 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);

    // It doesn't try forever.
    let hopeless = Behaviour {
        drops_left: u32::MAX,
        ..file
    };
    let (_, failed) = test.get("/b.bin", &hopeless).await;
    assert_failed(&failed, Problem::Network);
}

#[tokio::test]
async fn connections_that_break_together_are_one_failure() {
    let test = Setup::with(|config| {
        config.attempts = 3;
        config.retry_delay = Duration::from_millis(300);
    })
    .await;
    let file = Behaviour {
        speed: Some(MB / 4),
        drop_after: Some(300_000),
        drops_left: 16,
        ..Behaviour::new(10 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
    // They really broke, and all of them.
    assert!(test.server.stats("/a.bin").requests.len() >= 32);
}

#[tokio::test]
async fn busy_servers_get_fewer_connections() {
    let test = Setup::new().await;
    for (path, status) in [("/a.bin", 429), ("/b.bin", 503)] {
        let file = Behaviour {
            max_connections: Some(3),
            busy_status: status,
            speed: Some(3 * MB),
            ..Behaviour::new(8 * MB)
        };
        let (_, done) = test.get(path, &file).await;
        assert_done(&done);
        test.check(&path[1..], &file);
        let stats = test.server.stats(path);
        let refused = stats.requests.iter().filter(|r| r.status == status);
        assert!((1..=8).contains(&refused.count()));
    }
}

#[tokio::test]
async fn a_server_that_allows_few_connections_gets_few() {
    // More are refused at once than failures would end a download.
    let test = Setup::with(|config| {
        config.connections = 32;
        config.attempts = 3;
    })
    .await;
    for (path, hangs_up) in [("/a.bin", false), ("/b.bin", true)] {
        let file = Behaviour {
            max_connections: Some(2),
            hangs_up,
            speed: Some(8 * MB),
            ..Behaviour::new(40 * MB)
        };
        let (_, done) = test.get(path, &file).await;
        assert_done(&done);
        test.check(&path[1..], &file);
        let stats = test.server.stats(path);
        let refused = |one: &&oxihaul_test_server::Request| one.status != 206;
        let refused = stats.requests.iter().filter(refused).count();
        assert!((1..=40).contains(&refused), "{path}: {refused} refused");
    }
}

#[tokio::test]
async fn waits_as_long_as_the_server_asks() {
    let test = Setup::new().await;
    let file = Behaviour {
        busy_left: 2,
        retry_after: Some("1".into()),
        ..Behaviour::new(MB)
    };
    let start = Instant::now();
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test]
async fn servers_that_never_answer() {
    let test = Setup::with(|config| {
        config.connect_timeout = Duration::from_millis(100);
        config.read_timeout = Duration::from_millis(200);
        config.attempts = 2;
    })
    .await;
    let file = Behaviour {
        silent: true,
        ..Behaviour::new(MB)
    };
    let (id, failed) = test.get("/a.bin", &file).await;
    assert_failed(&failed, Problem::Network);
    assert_eq!(test.server.stats("/a.bin").requests.len(), 3);
    test.server.change("/a.bin", |file| file.silent = false);
    assert_done(&test.resume(id).await);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn paused_downloads_continue() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let id = test.partial("/a.bin", &file).await;
    let before = test.engine.get(id).await.unwrap().written;
    let sent = test.server.stats("/a.bin").bytes_sent;
    assert_done(&test.resume(id).await);
    test.check("a.bin", &file);
    let sent = test.server.stats("/a.bin").bytes_sent - sent;
    assert!(
        sent < file.size - before + 2 * MB,
        "sent {sent} after {before}"
    );
}

#[tokio::test]
async fn expired_links_can_be_replaced() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let id = test.partial("/old.bin", &file).await;
    for status in [401, 403, 404, 410] {
        test.server
            .change("/old.bin", |file| file.expired = Some(status));
        let expired = test.resume(id).await;
        assert_eq!(expired.state, State::LinkExpired, "{status}: {expired:?}");
    }
    let before = test.engine.get(id).await.unwrap().written;
    assert!(before > MB);

    let link = test.server.add("/new.bin", file.clone());
    test.engine.replace_link(id, &link).await.unwrap();
    assert_done(&test.resume(id).await);
    // The name stays, and only the rest was fetched.
    test.check("old.bin", &file);
    let sent = test.server.stats("/new.bin").bytes_sent;
    assert!(
        sent < file.size - before + 2 * MB,
        "sent {sent} after {before}"
    );
}

#[tokio::test]
async fn a_replaced_link_to_another_file_is_refused() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let id = test.partial("/a.bin", &file).await;
    let before = test.engine.get(id).await.unwrap().written;
    let bigger = Behaviour {
        etag: None,
        last_modified: None,
        ..Behaviour::new(10 * MB + 1)
    };
    let newer = Behaviour {
        seed: 2,
        etag: Some("\"v2\"".into()),
        ..file.clone()
    };
    for (path, other) in [("/bigger", bigger), ("/newer", newer)] {
        let link = test.server.add(path, other);
        test.engine.replace_link(id, &link).await.unwrap();
        assert_failed(&test.resume(id).await, Problem::Changed);
        assert_eq!(test.engine.get(id).await.unwrap().written, before);
    }
    // The right link still works.
    let link = test.server.url("/a.bin");
    test.engine.replace_link(id, &link).await.unwrap();
    assert_done(&test.resume(id).await);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn changed_files_wait_for_permission() {
    let test = Setup::new().await;
    let id = test.partial("/a.bin", &Behaviour::new(10 * MB)).await;
    let new = Behaviour {
        seed: 2,
        etag: Some("\"v2\"".into()),
        ..Behaviour::new(9 * MB)
    };
    test.server.add("/a.bin", new.clone());
    assert_failed(&test.resume(id).await, Problem::Changed);
    assert_eq!(test.names(), ["a.bin.part"]);
    test.engine.restart(id).await.unwrap();
    assert_done(&test.resume(id).await);
    test.check("a.bin", &new);
    assert_eq!(test.names(), ["a.bin"]);
}

#[tokio::test]
async fn files_that_change_during_the_download_are_never_mixed() {
    let test = Setup::new().await;
    let file = Behaviour {
        speed: Some(MB / 4),
        drop_after: Some(300_000),
        ..Behaviour::new(10 * MB)
    };
    let running = test.begin(test.new_download("/a.bin", &file)).await;
    let started = |now: &Progress| now.received > MB / 2;
    running.progress().wait_for(started).await.unwrap();
    test.server.change("/a.bin", |file| {
        file.seed = 2;
        file.etag = Some("\"v2\"".into());
    });
    assert_failed(&running.ended().await, Problem::Changed);
}

#[tokio::test]
async fn servers_that_stop_supporting_ranges() {
    let test = Setup::new().await;
    let id = test.partial("/a.bin", &Behaviour::new(10 * MB)).await;
    test.server.change("/a.bin", |file| file.ranges = false);
    assert_failed(&test.resume(id).await, Problem::Changed);
}

#[tokio::test]
async fn warns_when_the_file_cannot_be_compared() {
    let test = Setup::new().await;
    let file = Behaviour {
        etag: None,
        last_modified: None,
        ..Behaviour::new(10 * MB)
    };
    let id = test.partial("/a.bin", &file).await;
    assert!(test.engine.get(id).await.unwrap().warning.is_none());
    let done = test.resume(id).await;
    assert_done(&done);
    assert!(done.warning.is_some());
    test.check("a.bin", &file);
}

#[tokio::test]
async fn weak_etags_are_not_trusted() {
    let test = Setup::new().await;
    let file = Behaviour {
        etag: Some("W/\"v1\"".into()),
        ..Behaviour::new(10 * MB)
    };
    let id = test.partial("/a.bin", &file).await;
    assert_done(&test.resume(id).await);
    test.check("a.bin", &file);
    let requests = test.server.stats("/a.bin").requests;
    let date = file.last_modified.unwrap();
    assert_eq!(requests.last().unwrap().headers["if-range"], date);
}

#[tokio::test]
async fn links_that_work_only_once() {
    let test = Setup::new().await;
    let file = Behaviour {
        requests_left: Some(1),
        speed: Some(10 * MB),
        ..Behaviour::new(6 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn servers_that_lie_about_the_size() {
    let test = Setup::with(|config| config.attempts = 2).await;
    for ranges in [true, false] {
        let file = Behaviour {
            claimed_size: Some(3 * MB),
            ranges,
            ..Behaviour::new(2 * MB)
        };
        let (_, failed) = test.get("/a.bin", &file).await;
        assert_failed(&failed, Problem::Network);
        assert!(!test.files.join("a.bin").exists());
    }
}

#[tokio::test]
async fn redirects() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let target = test.server.add("/real name.bin", file.clone());
    let redirect = Behaviour {
        redirect: Some(target.replace(' ', "%20")),
        ..Behaviour::new(0)
    };
    // The test server compares paths as they are sent.
    test.server.add("/real%20name.bin", file.clone());
    let (_, done) = test.get("/link", &redirect).await;
    assert_done(&done);
    test.check("real name.bin", &file);
    // Segments go straight to the target.
    assert_eq!(test.server.stats("/link").requests.len(), 1);
    assert!(test.server.stats("/real%20name.bin").requests.len() > 1);
}

const COOKIE: &str = "session=5ecret-c00kie; é=1";

fn with_cookies(new: NewDownload) -> NewDownload {
    NewDownload {
        cookies: Some(Cookies::new(COOKIE)),
        user_agent: Some("Firefox/162.0".into()),
        ..new
    }
}

/// Everything the database holds on disk, including its log.
fn database(test: &Setup) -> Vec<u8> {
    ["oxihaul.db", "oxihaul.db-wal"]
        .iter()
        .flat_map(|name| fs::read(test.config.data_dir.join(name)).unwrap_or_default())
        .collect()
}

fn contains(data: &[u8], text: &str) -> bool {
    data.windows(text.len()).any(|part| part == text.as_bytes())
}

#[tokio::test]
async fn cookies_are_sent_and_then_forgotten() {
    let test = Setup::new().await;
    let file = Behaviour {
        needs_cookie: Some(COOKIE.into()),
        ..Behaviour::new(10 * MB)
    };
    let new = with_cookies(test.new_download("/a.bin", &file));
    assert!(
        !format!("{new:?}").contains("5ecret"),
        "cookies are private"
    );
    let id = test.engine.add(new).await.unwrap();
    assert!(contains(&database(&test), "5ecret"), "it survives a crash");
    // Continuing needs them again.
    test.server
        .change("/a.bin", |file| file.speed = Some(MB / 2));
    let running = test.engine.start(id).await.unwrap();
    let some = |now: &Progress| now.received > MB;
    running.progress().wait_for(some).await.unwrap();
    test.engine.pause(id).await.unwrap();
    test.server.change("/a.bin", |file| file.speed = None);
    assert_done(&test.resume(id).await);

    test.check("a.bin", &file);
    let requests = test.server.stats("/a.bin").requests;
    assert!(requests.len() > 2);
    for request in requests {
        assert_eq!(request.headers["cookie"], COOKIE);
        assert_eq!(request.headers["user-agent"], "Firefox/162.0");
    }
    assert!(!contains(&database(&test), "5ecret"), "they are gone");
}

#[tokio::test]
async fn removing_a_download_forgets_its_cookies() {
    let test = Setup::new().await;
    let new = with_cookies(test.new_download("/a.bin", &Behaviour::new(MB)));
    let id = test.engine.add(new).await.unwrap();
    test.engine.remove(id, false).await.unwrap();
    assert!(!contains(&database(&test), "5ecret"));
}

#[tokio::test]
async fn cookies_never_reach_another_site() {
    let test = Setup::new().await;
    let elsewhere = TestServer::start().await;
    let file = Behaviour::new(10 * MB);
    let away = Behaviour {
        redirect: Some(elsewhere.add("/a.bin", file.clone())),
        ..Behaviour::new(0)
    };
    // From the first site to itself, and only then away.
    let first = Behaviour {
        redirect: Some(test.server.add("/away", away)),
        ..Behaviour::new(0)
    };
    let running = test
        .begin(with_cookies(test.new_download("/first", &first)))
        .await;
    assert_done(&running.ended().await);
    test.check("a.bin", &file);
    for path in ["/first", "/away"] {
        let requests = test.server.stats(path).requests;
        assert_eq!(requests[0].headers["cookie"], COOKIE, "{path}");
    }
    let requests = elsewhere.stats("/a.bin").requests;
    assert!(requests.len() > 1, "several connections");
    for request in requests {
        assert!(!request.headers.contains_key("cookie"), "{request:?}");
    }
}

#[tokio::test]
async fn a_replaced_link_keeps_cookies_only_on_the_same_site() {
    let test = Setup::new().await;
    let elsewhere = TestServer::start().await;
    let file = Behaviour::new(MB);
    let new = with_cookies(test.new_download("/a.bin", &file));
    let id = test.engine.add(new).await.unwrap();
    let same = test.server.add("/b.bin", file.clone());
    test.engine.replace_link(id, &same).await.unwrap();
    assert!(contains(&database(&test), "5ecret"));

    let other = elsewhere.add("/c.bin", file.clone());
    test.engine.replace_link(id, &other).await.unwrap();
    assert!(!contains(&database(&test), "5ecret"));
    assert_done(&test.resume(id).await);
    let requests = elsewhere.stats("/c.bin").requests;
    assert!(!requests[0].headers.contains_key("cookie"));
}

#[tokio::test]
async fn cookies_cannot_add_other_headers() {
    let test = Setup::new().await;
    let link = test.server.add("/a.bin", Behaviour::new(MB));
    for (cookies, agent) in [("a=1\r\nHost: b.test", "x"), ("a=1", "x\ny: 1")] {
        let new = NewDownload {
            cookies: Some(Cookies::new(cookies)),
            user_agent: Some(agent.into()),
            ..NewDownload::new(&link, &test.files)
        };
        let error = test.engine.add(new).await.unwrap_err();
        assert!(matches!(error, Error::BadHeader), "{error}");
    }
    assert!(test.engine.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_expired_redirect_is_asked_for_again() {
    let test = Setup::with(|config| config.connections = 1).await;
    let file = Behaviour {
        drop_after: Some(MB),
        drops_left: 1,
        requests_left: Some(1),
        // Leaves time to change the redirect before the connection drops.
        speed: Some(MB / 3),
        ..Behaviour::new(4 * MB)
    };
    let first = test.server.add("/first", file.clone());
    let redirect = Behaviour {
        redirect: Some(first),
        ..Behaviour::new(0)
    };
    let new = NewDownload {
        file_name: Some("a.bin".into()),
        ..test.new_download("/link", &redirect)
    };
    let second = test.server.add("/second", Behaviour::new(4 * MB));
    let running = test.begin(new).await;
    let started = |now: &Progress| now.received > 0;
    running.progress().wait_for(started).await.unwrap();
    test.server
        .change("/link", |link| link.redirect = Some(second));
    assert_done(&running.ended().await);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn names_from_the_server_are_made_safe() {
    let test = Setup::new().await;
    let header = |value: &str| Behaviour {
        content_disposition: Some(value.into()),
        ..Behaviour::new(1000)
    };
    for (value, name) in [
        ("attachment; filename=\"report.pdf\"", "report.pdf"),
        ("attachment; filename=\"../../evil.sh\"", "evil.sh"),
        ("attachment; filename=\"CON.txt\"", "_CON.txt"),
        (
            "attachment; filename*=UTF-8''%E6%97%A5%E6%9C%AC.zip",
            "日本.zip",
        ),
    ] {
        let file = header(value);
        let (_, done) = test.get("/x", &file).await;
        assert_done(&done);
        assert_eq!(done.file_name.as_deref(), Some(name));
        test.check(name, &file);
    }
}

#[tokio::test]
async fn names_already_in_use_get_a_number() {
    let test = Setup::new().await;
    fs::create_dir_all(&test.files).unwrap();
    fs::write(test.files.join("A.BIN"), "mine").unwrap();
    let file = Behaviour::new(1000);
    let (_, done) = test.get("/a.bin", &file).await;
    assert_eq!(done.file_name.as_deref(), Some("a (1).bin"));
    test.check("a (1).bin", &file);
    assert_eq!(fs::read(test.files.join("A.BIN")).unwrap(), b"mine");
}

#[tokio::test]
async fn a_name_taken_during_the_download_is_left_alone() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let id = test.partial("/a.bin", &file).await;
    fs::write(test.files.join("a.bin"), "mine").unwrap();
    let done = test.resume(id).await;
    assert_done(&done);
    assert_eq!(done.file_name.as_deref(), Some("a (1).bin"));
    test.check("a (1).bin", &file);
    assert_eq!(fs::read(test.files.join("a.bin")).unwrap(), b"mine");
}

#[tokio::test]
async fn many_downloads_with_one_name() {
    let test = Setup::new().await;
    let file = Behaviour::new(2 * MB);
    let new = test.new_download("/a.bin", &file);
    let mut running = Vec::new();
    for _ in 0..5 {
        running.push(test.begin(new.clone()).await);
    }
    for download in running {
        let done = download.ended().await;
        assert_done(&done);
        test.check(&done.file_name.unwrap(), &file);
    }
    assert_eq!(test.names().len(), 5);
}

#[tokio::test]
async fn checksums() {
    let test = Setup::new().await;
    let file = Behaviour::new(2 * MB);
    let right = NewDownload {
        checksum: Some(file.sha256().parse().unwrap()),
        ..test.new_download("/a.bin", &file)
    };
    assert_done(&test.begin(right).await.ended().await);

    let wrong = NewDownload {
        checksum: Some("ab".repeat(32).parse().unwrap()),
        ..test.new_download("/b.bin", &file)
    };
    assert_failed(&test.begin(wrong).await.ended().await, Problem::Checksum);
    assert_eq!(test.names(), ["a.bin", "b.bin.part"]);
}

#[tokio::test]
async fn one_download_can_be_limited() {
    let test = Setup::new().await;
    let file = Behaviour::new(2 * MB);
    let limited = NewDownload {
        speed_limit: Some(MB),
        ..test.new_download("/a.bin", &file)
    };
    let start = Instant::now();
    assert_done(&test.begin(limited).await.ended().await);
    let seconds = start.elapsed().as_secs_f64();
    assert!((1.9..8.0).contains(&seconds), "{seconds}");
    test.check("a.bin", &file);
}

#[tokio::test]
async fn all_downloads_share_the_global_limit() {
    let test = Setup::with(|config| config.speed_limit = Some(MB)).await;
    let file = Behaviour::new(MB);
    let start = Instant::now();
    let a = test.begin(test.new_download("/a.bin", &file)).await;
    let b = test.begin(test.new_download("/b.bin", &file)).await;
    assert_done(&a.ended().await);
    assert_done(&b.ended().await);
    let seconds = start.elapsed().as_secs_f64();
    assert!((1.9..8.0).contains(&seconds), "{seconds}");
}

#[tokio::test]
async fn small_files_count_towards_the_limit() {
    let test = Setup::with(|config| config.speed_limit = Some(10_000)).await;
    // Each of these arrives in a single piece.
    let file = Behaviour::new(5_000);
    let new = test.new_download("/a.bin", &file);
    let start = Instant::now();
    let mut running = Vec::new();
    for _ in 0..4 {
        running.push(test.begin(new.clone()).await);
    }
    for download in running {
        assert_done(&download.ended().await);
    }
    let seconds = start.elapsed().as_secs_f64();
    assert!(seconds > 1.9, "{seconds}");
}

#[tokio::test]
async fn limits_change_while_downloading() {
    let test = Setup::with(|config| config.speed_limit = Some(1000)).await;
    let file = Behaviour::new(5 * MB);
    let running = test.begin(test.new_download("/a.bin", &file)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let start = Instant::now();
    test.engine.set_speed_limit(None);
    assert_done(&running.ended().await);
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn another_process_can_pause_and_see_downloads() {
    let test = Setup::new().await;
    let other = Engine::open(test.config.clone()).unwrap();
    let file = Behaviour {
        speed: Some(MB / 4),
        ..Behaviour::new(30 * MB)
    };
    let running = test.begin(test.new_download("/a.bin", &file)).await;
    let started = |now: &Progress| now.received > 0;
    running.progress().wait_for(started).await.unwrap();
    let id = running.id;

    assert!(other.list().await.unwrap()[0].state.is_active());
    assert!(matches!(
        other.start(id).await,
        Err(Error::AlreadyRunning(_))
    ));
    other.pause(id).await.unwrap();
    assert_eq!(running.ended().await.state, State::Paused);
    test.server.change("/a.bin", |file| file.speed = None);
    assert_done(&other.start(id).await.unwrap().ended().await);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn removing_deletes_unfinished_files_only() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let slow = Behaviour {
        speed: Some(MB / 4),
        ..file.clone()
    };
    let running = test.begin(test.new_download("/slow.bin", &slow)).await;
    let started = |now: &Progress| now.received > 0;
    running.progress().wait_for(started).await.unwrap();
    test.engine.remove(running.id, false).await.unwrap();
    assert!(test.names().is_empty());

    let (kept, _) = test.get("/kept.bin", &file).await;
    let (deleted, _) = test.get("/deleted.bin", &file).await;
    test.engine.remove(kept, false).await.unwrap();
    test.engine.remove(deleted, true).await.unwrap();
    assert_eq!(test.names(), ["kept.bin"]);
    assert!(test.engine.list().await.unwrap().is_empty());
    assert!(matches!(
        test.engine.start(kept).await,
        Err(Error::NoSuchDownload(_))
    ));
}

/// Changes the database the way a crash at a bad moment would leave it.
fn edit(test: &Setup, sql: &str) {
    let path = test.config.data_dir.join("oxihaul.db");
    let db = rusqlite::Connection::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(sql, []).unwrap();
}

#[tokio::test]
async fn a_crash_right_after_the_final_rename() {
    let test = Setup::new().await;
    for (path, size) in [("/a.bin", MB), ("/empty.bin", 0)] {
        let file = Behaviour::new(size);
        let (id, _) = test.get(path, &file).await;
        edit(&test, "UPDATE downloads SET state = 'finishing'");
        let requests = test.server.stats(path).requests.len();
        assert_done(&test.resume(id).await);
        test.check(&path[1..], &file);
        assert_eq!(test.server.stats(path).requests.len(), requests);
        test.engine.remove(id, false).await.unwrap();
    }
    assert_eq!(test.names(), ["a.bin", "empty.bin"]);
}

#[tokio::test]
async fn missing_or_damaged_progress_is_noticed() {
    let test = Setup::new().await;
    let file = Behaviour::new(10 * MB);
    let id = test.partial("/a.bin", &file).await;
    let part = test.files.join("a.bin.part");
    fs::File::options()
        .write(true)
        .open(&part)
        .unwrap()
        .set_len(1000)
        .unwrap();
    assert_failed(&test.resume(id).await, Problem::Damaged);
    fs::remove_file(&part).unwrap();
    assert_failed(&test.resume(id).await, Problem::Damaged);
    edit(
        &test,
        "UPDATE segments SET start = start + 1 WHERE start > 0",
    );
    assert_failed(&test.resume(id).await, Problem::Damaged);
    test.engine.restart(id).await.unwrap();
    assert_done(&test.resume(id).await);
    test.check("a.bin", &file);
}

#[tokio::test]
async fn a_file_goes_where_it_was_sent_while_downloading() {
    let test = Setup::new().await;
    // On many computers this is another disk than the one for temporary files.
    let elsewhere = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let folder = elsewhere.path().join("new");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("A.bin"), "old").unwrap();

    // A link that works only once: stopping it would lose the file.
    let file = Behaviour {
        speed: Some(MB),
        ..Behaviour::new(MB)
    };
    let running = test.begin(test.new_download("/a.bin", &file)).await;
    let id = running.id;
    let begun = |now: &Progress| now.received > 0;
    running.progress().wait_for(begun).await.unwrap();
    let before = test.server.stats("/a.bin").requests.len();
    test.engine.set_folder(id, &folder).await.unwrap();
    let end = running.ended().await;
    assert_done(&end);
    assert_eq!(end.file_name.as_deref(), Some("a (1).bin"));
    assert_eq!(end.warning, None);
    assert_eq!(test.server.stats("/a.bin").requests.len(), before);
    let path = test.engine.get(id).await.unwrap().path().unwrap();
    assert_eq!(path, folder.join("a (1).bin"));
    assert!(fs::read(path).unwrap() == file.read(0, MB as usize));
    assert_eq!(fs::read(folder.join("A.bin")).unwrap(), b"old");
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
    assert!(test.names().is_empty(), "nothing is left behind");
}

#[tokio::test]
async fn a_finished_file_can_move() {
    let test = Setup::new().await;
    let file = Behaviour::new(1000);
    let (id, _) = test.get("/a.bin", &file).await;
    // The same folder changes nothing.
    test.engine.set_folder(id, &test.files).await.unwrap();
    test.check("a.bin", &file);
    let folder = test.files.join("new");
    test.engine.set_folder(id, &folder).await.unwrap();
    let download = test.engine.get(id).await.unwrap();
    assert_eq!(download.path().unwrap(), folder.join("a.bin"));
    test.check("new/a.bin", &file);

    // A folder can't be made where a file is.
    test.engine
        .set_folder(id, &folder.join("a.bin"))
        .await
        .unwrap();
    let download = test.engine.get(id).await.unwrap();
    assert_eq!(download.path().unwrap(), folder.join("a.bin"));
    assert!(download.warning.unwrap().contains("still in"));
    test.check("new/a.bin", &file);

    let gone = test.engine.set_folder(id + 1, &folder).await;
    assert!(matches!(gone, Err(Error::NoSuchDownload(_))));
}

#[tokio::test]
async fn a_file_without_room_begins_in_another_folder() {
    let test = Setup::new().await;
    // More than a test machine has, less than file systems allow.
    let huge = Behaviour::new(8 << 40);
    let (id, ended) = test.get("/a.bin", &huge).await;
    assert_eq!(ended.state, State::Paused);
    assert_eq!(ended.problem, Some(Problem::DiskFull));
    assert_eq!(ended.file_name.as_deref(), Some("a.bin"));
    assert_eq!(ended.size, Some(huge.size));
    let download = test.engine.get(id).await.unwrap();
    assert_eq!(download.file_name.as_deref(), Some("a.bin"));
    assert_eq!(download.size, Some(huge.size));
    assert!(!download.has_begun());
    assert_eq!(fs::read_dir(&test.files).unwrap().count(), 0);

    let folder = test.files.join("new");
    test.engine.set_folder(id, &folder).await.unwrap();
    assert_eq!(test.engine.get(id).await.unwrap().folder, folder);
    // As if there were enough room.
    let file = Behaviour::new(1000);
    test.server.add("/a.bin", file.clone());
    let ended = test.engine.start(id).await.unwrap().ended().await;
    assert_eq!(ended.state, State::Done, "{ended:?}");
    test.check("new/a.bin", &file);
    assert_eq!(fs::read_dir(&test.files).unwrap().count(), 1);
}

#[tokio::test]
async fn a_move_that_a_crash_stopped_is_finished_later() {
    let test = Setup::new().await;
    let file = Behaviour::new(1000);
    let (id, _) = test.get("/a.bin", &file).await;
    let folder = test.files.join("new");
    let sql = format!("UPDATE downloads SET move_to = '{}'", folder.display());
    edit(&test, &sql);
    test.engine.finish_moves().await.unwrap();
    test.check("new/a.bin", &file);

    // This time it came after the move.
    let sql = format!("UPDATE downloads SET folder = '{}'", test.files.display());
    edit(&test, &sql);
    edit(
        &test,
        &sql.replace("SET folder", "SET move_to").replace(
            &test.files.display().to_string(),
            &folder.display().to_string(),
        ),
    );
    test.engine.finish_moves().await.unwrap();
    let download = test.engine.get(id).await.unwrap();
    assert_eq!(download.path().unwrap(), folder.join("a.bin"));
    assert_eq!(download.warning, None);
}

#[tokio::test]
async fn bad_links_are_refused() {
    let test = Setup::new().await;
    for link in ["", "file:///etc/passwd", "ftp://a.test/b", "magnet:?xt=1"] {
        let new = NewDownload::new(link, &test.files);
        assert!(matches!(test.engine.add(new).await, Err(Error::BadLink)));
    }
}

/// A download that lasts until its speed is changed.
fn endless() -> Behaviour {
    Behaviour {
        speed: Some(20_000),
        ..Behaviour::new(3 * MB)
    }
}

#[tokio::test]
async fn the_settings_choose_the_connections() {
    let test = Setup::new().await;
    let settings = Settings {
        connections: Some(1),
        ..Settings::default()
    };
    test.engine.save_settings(settings).await.unwrap();
    let file = Behaviour {
        speed: Some(5 * MB),
        ..Behaviour::new(8 * MB)
    };
    let (_, done) = test.get("/a.bin", &file).await;
    assert_done(&done);
    assert_eq!(test.server.stats("/a.bin").requests.len(), 1);
}

#[tokio::test]
async fn the_queue_starts_the_next_when_one_ends() {
    let test = Setup::new().await;
    let mut ids = Vec::new();
    for path in ["/a", "/b", "/c"] {
        let new = test.new_download(path, &endless());
        ids.push(test.engine.add(new).await.unwrap());
    }
    // Added, but nobody said when.
    assert!(test.engine.run_queue(2).await.unwrap().is_empty());

    test.engine.queue(&ids).await.unwrap();
    let mut running = test.engine.run_queue(2).await.unwrap();
    assert_eq!(
        running.iter().map(|one| one.id).collect::<Vec<_>>(),
        ids[..2]
    );
    assert!(test.engine.run_queue(2).await.unwrap().is_empty());
    let list = test.engine.list().await.unwrap();
    assert_eq!((list[2].state, list[2].waiting), (State::Queued, true));
    // Those that run already don't go back.
    test.engine.queue(&ids).await.unwrap();
    assert!(!test.engine.list().await.unwrap()[0].waiting);

    test.server.change("/a", |file| file.speed = None);
    assert_done(&running.remove(0).ended().await);
    let next = test.engine.run_queue(2).await.unwrap();
    assert_eq!((next.len(), next[0].id), (1, ids[2]));

    test.engine.pause_all().await.unwrap();
    for download in &test.engine.list().await.unwrap()[1..] {
        assert_eq!((download.state, download.waiting), (State::Paused, false));
    }
}

#[tokio::test]
async fn the_user_can_go_before_the_queue_and_leave_it() {
    let test = Setup::new().await;
    let mut ids = Vec::new();
    for path in ["/a", "/b", "/c", "/d"] {
        let new = test.new_download(path, &endless());
        ids.push(test.engine.add(new).await.unwrap());
    }
    test.engine.queue(&ids).await.unwrap();
    // One runs because the user wants it now, and counts too.
    let now = test.engine.start(ids[3]).await.unwrap();
    assert!(test.engine.run_queue(1).await.unwrap().is_empty());
    test.engine.pause(ids[0]).await.unwrap();
    test.engine.queue_first(&[ids[2]]).await.unwrap();
    test.engine.pause(now.id).await.unwrap();
    now.ended().await;
    let next = test.engine.run_queue(1).await.unwrap();
    assert_eq!(next[0].id, ids[2]);
    let list = test.engine.list().await.unwrap();
    assert_eq!((list[0].state, list[0].waiting), (State::Paused, false));
    assert!(list[1].waiting);
    test.engine.pause_all().await.unwrap();
}

#[tokio::test]
async fn suspended_downloads_come_first_at_the_next_start() {
    let test = Setup::new().await;
    let mut ids = Vec::new();
    for path in ["/a", "/b", "/c"] {
        let new = test.new_download(path, &endless());
        ids.push(test.engine.add(new).await.unwrap());
    }
    test.engine.queue(&ids).await.unwrap();
    let running = test.engine.run_queue(2).await.unwrap();
    test.engine.suspend().await.unwrap();
    for one in running {
        assert_eq!(one.ended().await.state, State::Paused);
    }
    let again = Engine::open(test.config.clone()).unwrap();
    let running = again.run_queue(3).await.unwrap();
    assert_eq!(running.iter().map(|one| one.id).collect::<Vec<_>>(), ids);
    again.pause_all().await.unwrap();
}

#[tokio::test]
async fn new_files_go_to_the_folder_of_their_category() {
    let test = Setup::new().await;
    let folder = test.files.join("films");
    let mut categories = test.engine.categories().await.unwrap();
    let video = &mut categories[0];
    video.folder = Some(folder.clone());
    video.extensions = "*.MP4, webm".into();
    test.engine.save_category(video.clone()).await.unwrap();
    let video = video.id;

    let named = |name: &str| Behaviour {
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        ..Behaviour::new(MB)
    };
    let mut seen = Vec::new();
    for (path, name, sort) in [
        ("/a", "a.mp4", Sort::Folder),
        ("/b", "b.xyz", Sort::Folder),
        ("/c", "c.mp4", Sort::Category),
        ("/d", "d.mp4", Sort::Off),
    ] {
        let mut new = test.new_download(path, &named(name));
        new.sort = sort;
        let running = test.begin(new).await;
        let id = running.id;
        assert_done(&running.ended().await);
        let download = test.engine.get(id).await.unwrap();
        assert!(download.path().unwrap().exists());
        seen.push((download.category, download.folder));
    }
    let files = test.files.clone();
    let expected = [
        (Some(video), folder),
        (None, files.clone()),
        // Someone already chose the folder.
        (Some(video), files.clone()),
        (None, files),
    ];
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn a_site_is_left_and_taken_again() {
    let test = Setup::new().await;
    let rules = async || {
        let rules = test.engine.site_rules().await.unwrap();
        let rules = rules.into_iter();
        let rules = rules.map(|rule| (rule.site, rule.connections, rule.never_catch));
        rules.collect::<Vec<_>>()
    };
    let state = async |url: &str| {
        let rule = test.engine.site_of(url).await.unwrap();
        (rule.site, rule.never_catch)
    };
    let leave = async |url: &str, left| test.engine.leave_site(url, left).await.unwrap();

    let page = "https://www.a.test/page?x=1";
    assert_eq!(state(page).await, ("a.test".into(), false));
    assert!(rules().await.is_empty(), "asking changes nothing");
    assert_eq!(leave(page, true).await, "a.test");
    // The rule for the whole site is the one that decides, so it is the one that
    // changes. Nothing is left of it.
    let part = "http://files.a.test/";
    assert_eq!(state(part).await, ("a.test".into(), true));
    assert_eq!(leave(part, false).await, "a.test");
    assert_eq!(rules().await, []);

    // What else a rule says stays, also for a part of its site.
    let limit = SiteRule {
        site: "a.test".into(),
        connections: Some(2),
        never_catch: false,
    };
    test.engine.save_site_rule(limit).await.unwrap();
    assert_eq!(leave(part, true).await, "files.a.test");
    let both = [
        ("a.test".into(), Some(2), false),
        ("files.a.test".into(), Some(2), true),
    ];
    assert_eq!(rules().await, both);
    assert_eq!(leave(page, true).await, "a.test");
    assert_eq!(leave(part, false).await, "files.a.test");
    assert_eq!(state(part).await, ("files.a.test".into(), false));
    assert_eq!(state(page).await, ("a.test".into(), true));

    for bad in ["about:blank", "file:///a", "nonsense"] {
        assert!(test.engine.site_of(bad).await.is_err(), "{bad}");
        assert!(test.engine.leave_site(bad, true).await.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn some_downloads_stay_with_the_browser() {
    let test = Setup::new().await;
    let settings = Settings {
        left_types: "pdf txt".into(),
        ..Settings::default()
    };
    test.engine.save_settings(settings).await.unwrap();
    for (site, never_catch) in [("a.test", true), ("good.a.test", false)] {
        let rule = SiteRule {
            site: site.into(),
            connections: None,
            never_catch,
        };
        test.engine.save_site_rule(rule).await.unwrap();
    }
    for (url, name, said, left) in [
        ("http://a.test/a.zip", None, None, true),
        ("http://files.a.test/a.zip", None, None, true),
        // The rule for the smaller part of the site wins.
        ("http://x.good.a.test/a.zip", None, None, false),
        ("http://b.test/a.PDF?x=1", None, None, true),
        ("http://b.test/a.zip", None, None, false),
        ("http://b.test/a.zip", Some("a.txt"), None, true),
        (
            "http://b.test/a",
            None,
            Some("attachment; filename=b.pdf"),
            true,
        ),
    ] {
        let answer = test.engine.is_left_to_browser(url, name, said, None).await;
        assert_eq!(answer.unwrap(), left, "{url} {name:?} {said:?}");
    }
    // The page counts as well as the file. A page that isn't on the web doesn't.
    for (page, left) in [
        ("https://www.a.test/page", true),
        ("http://good.a.test/", false),
        ("about:blank", false),
    ] {
        let link = "http://b.test/a.zip";
        let answer = test.engine.is_left_to_browser(link, None, None, Some(page));
        assert_eq!(answer.await.unwrap(), left, "{page}");
    }
    let bad = SiteRule {
        site: "two words".into(),
        ..SiteRule::default()
    };
    let refused = test.engine.save_site_rule(bad).await;
    assert!(matches!(refused, Err(Error::BadSite)));
    let nameless = test.engine.save_category(Category::default()).await;
    assert!(matches!(nameless, Err(Error::NoName)));
}

/// A page with a video of 720p, its sound, and what else it says.
fn add_video(test: &Setup, more: serde_json::Value) -> String {
    let link = |name: &str| test.server.url(name);
    let mut page = serde_json::json!({"title": "Clip", "formats": [
        {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720,
         "filesize": 300_000, "protocol": "https", "url": link("/v")},
        {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128,
         "filesize": 100_000, "protocol": "https", "url": link("/a")},
    ]});
    for (name, value) in more.as_object().unwrap() {
        page[name] = value.clone();
    }
    test.server.add("/v", Behaviour::new(300_000));
    test.server.add("/a", Behaviour::new(100_000));
    test.server.add("/watch", Behaviour::page(page.to_string()))
}

async fn video(test: &Setup, choice: &str, more: serde_json::Value) -> NewDownload {
    let data_dir = &test.config.data_dir;
    oxihaul_stand_in::install(data_dir, &[Helper::YtDlp, Helper::Ffmpeg]);
    let page = Page {
        url: add_video(test, more),
        referer: None,
        media_url: None,
        streams: Vec::new(),
        title: None,
    };
    let listing = test.engine.media().list(&page).await.unwrap();
    let choice = listing.choice(choice).unwrap();
    NewDownload {
        file_name: Some(listing.file_name(choice)),
        media: Some(choice.recipe.clone()),
        ..NewDownload::new(&listing.link, &test.files)
    }
}

#[tokio::test]
async fn makes_a_video_and_its_audio() {
    let test = Setup::new().await;
    let new = video(&test, "video-720-mp4", serde_json::json!({})).await;
    let mut new = NewDownload {
        sort: Sort::Folder,
        ..new
    };
    let mut videos = test.engine.categories().await.unwrap().remove(0);
    videos.folder = Some(test.files.join("Videos"));
    test.engine.save_category(videos.clone()).await.unwrap();
    let running = test.begin(new.clone()).await;
    let id = running.id;
    let done = running.ended().await;
    assert_done(&done);
    assert_eq!((done.received, done.size), (400_000, Some(400_000)));
    let saved = test.engine.get(id).await.unwrap();
    assert_eq!((saved.size, saved.written), (Some(400_000), 400_000));
    assert_eq!(saved.category, Some(videos.id));
    let file = Behaviour::new(400_000);
    let made = fs::read(test.files.join("Videos").join("Clip.mp4")).unwrap();
    assert!(made[..300_000] == file.read(0, 300_000)[..]);
    assert!(made[300_000..] == file.read(0, 100_000)[..]);

    // The same name again, without a category.
    new.sort = Sort::Off;
    new.folder = test.files.join("Videos");
    assert_done(&test.begin(new).await.ended().await);
    let mut names: Vec<_> = fs::read_dir(test.files.join("Videos"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["Clip (1).mp4", "Clip.mp4"]);

    let sound = video(&test, "audio-m4a", serde_json::json!({})).await;
    assert_done(&test.begin(sound).await.ended().await);
    test.check("Clip.m4a", &Behaviour::new(100_000));
}

#[tokio::test]
async fn a_video_pauses_continues_and_leaves_nothing() {
    let test = Setup::new().await;
    let new = video(&test, "video-720-mp4", serde_json::json!({})).await;
    test.server.change("/a", |file| file.speed = Some(50_000));
    let running = test.begin(new.clone()).await;
    let id = running.id;
    let enough = |now: &Progress| now.received > 310_000;
    running.progress().wait_for(enough).await.unwrap();
    test.engine.pause(id).await.unwrap();
    assert_eq!(running.ended().await.state, State::Paused);
    assert_eq!(test.names(), ["Clip.mp4.part"]);
    assert!(test.engine.get(id).await.unwrap().written > 310_000);
    let sent = test.server.stats("/v").bytes_sent;
    test.server.change("/a", |file| file.speed = None);
    assert_done(&test.resume(id).await);
    assert_eq!(test.server.stats("/v").bytes_sent, sent);
    assert_eq!(test.names(), ["Clip.mp4"]);

    // Cancelled while it runs, and while it is paused.
    test.server.change("/a", |file| file.speed = Some(20_000));
    for pause in [false, true] {
        let running = test.begin(new.clone()).await;
        running.progress().wait_for(enough).await.unwrap();
        assert_eq!(test.names().len(), 2);
        if pause {
            test.engine.pause(running.id).await.unwrap();
        }
        test.engine.remove(running.id, false).await.unwrap();
        assert_eq!(test.names(), ["Clip.mp4"]);
    }
}

#[tokio::test]
async fn cancelling_a_video_stops_the_joining() {
    let test = Setup::new().await;
    let slow = serde_json::json!({"stand_in_slow_join": true});
    let new = video(&test, "video-720-mp4", slow).await;
    let running = test.begin(new).await;
    let mut progress = running.progress();
    let finishing = |now: &Progress| now.state == State::Finishing;
    progress.wait_for(finishing).await.unwrap();
    let held = test.files.join("Clip.mp4.part").join("media.temp.mkv");
    while !held.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    test.engine.remove(running.id, false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(test.names().is_empty(), "{:?}", test.names());
}

#[tokio::test]
async fn a_video_survives_a_crash_at_the_end() {
    let test = Setup::new().await;
    let new = video(&test, "audio-m4a", serde_json::json!({})).await;
    let id = test.engine.add(new).await.unwrap();
    assert_done(&test.resume(id).await);
    let file = test.files.join("Clip.m4a");
    let folder = test.files.join("Clip.m4a.part");
    let asked = test.server.stats("/watch").requests.len();
    let crash = || {
        let db = rusqlite::Connection::open(test.config.data_dir.join("oxihaul.db")).unwrap();
        db.execute("UPDATE downloads SET state = 'finishing'", [])
            .unwrap();
    };

    // The file has its name, but the folder is still there.
    crash();
    fs::create_dir(&folder).unwrap();
    assert_done(&test.resume(id).await);
    assert_eq!(test.names(), ["Clip.m4a"]);

    // The file is complete, but still in the folder.
    crash();
    fs::create_dir(&folder).unwrap();
    fs::rename(&file, folder.join("media.m4a")).unwrap();
    assert_done(&test.resume(id).await);
    assert_eq!(test.names(), ["Clip.m4a"]);
    test.check("Clip.m4a", &Behaviour::new(100_000));
    assert_eq!(test.server.stats("/watch").requests.len(), asked);
}

#[tokio::test]
async fn a_video_can_fail() {
    let test = Setup::with(|config| config.attempts = 3).await;
    let new = video(&test, "audio-m4a", serde_json::json!({})).await;

    // Busy for a while: it tries again.
    test.server.change("/a", |file| file.busy_left = 2);
    assert_done(&test.begin(new.clone()).await.ended().await);
    // Busy for good.
    test.server.change("/a", |file| file.busy_left = 1000);
    let running = test.begin(new.clone()).await;
    let id = running.id;
    let failed = running.ended().await;
    assert_failed(&failed, Problem::Network);
    let message = failed.message.unwrap();
    assert!(!message.contains("://"), "{message}");
    // Starting over works.
    test.server.change("/a", |file| file.busy_left = 0);
    test.engine.restart(id).await.unwrap();
    assert_done(&test.resume(id).await);

    // Refused each time: it says so, and soon gives up.
    test.server.change("/a", |file| file.expired = Some(403));
    let refused = "The site refuses to give this video.";
    let running = test.begin(new.clone()).await;
    let says = |now: &Progress| !now.ended && now.message.as_deref() == Some(refused);
    running.progress().wait_for(says).await.unwrap();
    let before = test.server.stats("/a").requests.len();
    let failed = running.ended().await;
    assert_failed(&failed, Problem::Server);
    assert_eq!(failed.message.as_deref(), Some(refused));
    assert!(test.server.stats("/a").requests.len() - before <= 2);
    test.server.change("/a", |file| file.expired = None);

    // The format is gone.
    let mut other = new.clone();
    other.media.as_mut().unwrap().formats = "x".into();
    assert_failed(&test.begin(other).await.ended().await, Problem::Server);
    // The program itself may be running, to be ready for the next page.
    let found = test.config.data_dir.join("helpers").join("yt-dlp.json");
    fs::remove_file(found).unwrap();
    // On other systems, an installed one could take its place.
    if test.engine.media().helpers().find(Helper::YtDlp).is_none() {
        let failed = test.begin(new).await.ended().await;
        assert_failed(&failed, Problem::NoHelpers);
    }
}

#[tokio::test]
async fn sound_of_another_type_gets_its_own_name() {
    let test = Setup::new().await;
    let new = video(
        &test,
        "audio-m4a",
        serde_json::json!({"stand_in_sound": "opus"}),
    )
    .await;
    let new = NewDownload {
        media: new.media.map(|recipe| Recipe {
            then: Then::Extract,
            ..recipe
        }),
        ..new
    };
    let done = test.begin(new).await.ended().await;
    assert_done(&done);
    assert_eq!(done.file_name.as_deref(), Some("Clip.opus"));
    assert_eq!(test.names(), ["Clip.opus"]);
}

#[tokio::test]
async fn a_new_speed_limit_reaches_a_running_video() {
    let test = Setup::new().await;
    let new = video(&test, "video-720-mp4", serde_json::json!({})).await;
    test.engine.set_speed_limit(Some(20_000));
    let start = Instant::now();
    let running = test.begin(new).await;
    let began = |now: &Progress| now.received > 0;
    running.progress().wait_for(began).await.unwrap();
    // With the old limit, this would take 20 seconds.
    test.engine.set_speed_limit(None);
    assert_done(&running.ended().await);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(test.names(), ["Clip.mp4"]);
}
