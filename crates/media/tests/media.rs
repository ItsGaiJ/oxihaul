//! Tries everything around yt-dlp, with a stand-in for it.

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use oxihaul_media::{
    Error, Fetch, Helper, Media, Order, Page, Recipe, Step, Stream, StreamKind, Then, Updates,
};
use oxihaul_test_server::{Behaviour, TestServer};
use serde_json::json;
use tokio::time::timeout;

fn page(url: String) -> Page {
    Page {
        url,
        referer: None,
        media_url: None,
        streams: Vec::new(),
        title: None,
    }
}

/// A video page with one video, its sound, and a small file with both.
fn add_video(server: &TestServer) -> String {
    let link = |name: &str| server.url(name);
    let answer = json!({"title": "Clip", "duration": 10, "formats": [
        {"format_id": "v", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720,
         "filesize": 300_000, "protocol": "https", "url": link("/v")},
        {"format_id": "a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128,
         "filesize": 100_000, "protocol": "https", "url": link("/a")},
        {"format_id": "o", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 100,
         "filesize": 90_000, "protocol": "https", "url": link("/o")},
    ]});
    server.add("/v", Behaviour::new(300_000));
    let other = |seed, size| Behaviour {
        seed,
        ..Behaviour::new(size)
    };
    server.add("/a", other(2, 100_000));
    server.add("/o", other(3, 90_000));
    server.add("/watch", Behaviour::page(answer.to_string()))
}

fn order<'a>(link: &'a str, recipe: &'a Recipe, folder: &'a Path) -> Order<'a> {
    Order {
        link,
        referer: None,
        recipe,
        folder,
        connections: 1,
        speed_limit: None,
        patience: Duration::from_secs(5),
    }
}

fn all(server: &TestServer, paths: &[&str]) -> Vec<u8> {
    paths
        .iter()
        .flat_map(|path| {
            let file = server.behaviour(path);
            file.read(0, file.size as usize)
        })
        .collect()
}

#[tokio::test]
async fn lists_and_downloads() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let link = add_video(&server);
    let media = Media::new(dir.path());
    assert_eq!(media.list(&page(link.clone())).await, Err(Error::NoHelpers));
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);

    let listing = media.list(&page(link.clone())).await.unwrap();
    assert_eq!(listing.title, "Clip");
    let again = media.list(&page(link.clone())).await.unwrap();
    assert_eq!(listing, again);
    assert_eq!(server.stats("/watch").requests.len(), 1, "it's remembered");

    for (choice, start, parts) in [
        ("video-720-mp4", "", &["/v", "/a"][..]),
        ("audio-m4a", "", &["/a"]),
        ("audio-opus", "", &["/o"]),
        ("mp3", "MP3", &["/a"]),
    ] {
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        let recipe = &listing.choice(choice).unwrap().recipe;
        let mut last = None;
        let mut finishing = false;
        let file = media
            .download(
                order(&listing.link, recipe, work.path()),
                |step| match step {
                    Step::Received { bytes, size } => last = Some((bytes, size)),
                    Step::Finishing => finishing = true,
                },
            )
            .await
            .unwrap();
        assert_eq!(last, Some((recipe.size.unwrap(), recipe.size)), "{choice}");
        assert_eq!(finishing, recipe.then != Then::Nothing, "{choice}");
        assert_eq!(file.extension().unwrap(), &recipe.extension[..]);
        let expected = [start.as_bytes().to_vec(), all(&server, parts)].concat();
        assert!(fs::read(&file).unwrap() == expected, "{choice}");
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1, "{choice}");
    }
}

#[tokio::test]
async fn is_ready_for_the_next_page() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let media = Media::new(dir.path());
    let link = add_video(&server);
    let look = async |number: u32, referer: Option<&str>| {
        let page = Page {
            referer: referer.map(String::from),
            ..page(format!("{link}?{number}"))
        };
        media.list(&page).await
    };
    look(1, None).await.unwrap();
    // From now on, only one that runs already can work.
    let program = media.helpers().find(Helper::YtDlp).unwrap().program;
    fs::rename(&program, program.with_extension("old")).unwrap();
    fs::write(&program, "not a program").unwrap();
    // It can't be told about the page around another.
    assert!(look(2, Some("http://a.test/")).await.is_err());
    assert_eq!(look(3, None).await.unwrap().title, "Clip");
    assert!(look(4, None).await.is_err());
}

#[tokio::test]
async fn stops_and_continues() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let link = add_video(&server);
    server.change("/a", |file| file.speed = Some(50_000));
    let media = Media::new(dir.path());
    let listing = media.list(&page(link)).await.unwrap();
    let recipe = &listing.choice("video-720-mp4").unwrap().recipe;
    let work = tempfile::tempdir_in(dir.path()).unwrap();
    let order = order(&listing.link, recipe, work.path());

    let (sender, mut steps) = tokio::sync::mpsc::unbounded_channel();
    tokio::select! {
        result = media.download(order, |step| sender.send(step).unwrap()) => {
            panic!("it should still run: {result:?}");
        }
        () = async {
            while let Some(step) = steps.recv().await {
                if matches!(step, Step::Received { bytes, .. } if bytes > 320_000) {
                    break;
                }
            }
        } => {}
    }
    let sent = server.stats("/v").bytes_sent;
    server.change("/a", |file| file.speed = None);
    let file = media.download(order, |_| {}).await.unwrap();
    assert!(fs::read(file).unwrap() == all(&server, &["/v", "/a"]));
    assert_eq!(
        server.stats("/v").bytes_sent,
        sent,
        "the first file was there"
    );
    let rest = server.stats("/a").requests.pop().unwrap();
    assert!(rest.headers.contains_key("range"), "{rest:?}");
}

/// FFmpeg is started by yt-dlp, and has to end with it.
#[tokio::test]
async fn stopping_also_stops_what_yt_dlp_started() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let link = add_video(&server);
    server.change("/watch", |page| {
        let text = String::from_utf8(page.read(0, page.size as usize)).unwrap();
        let slow = text.replacen('{', "{\"stand_in_slow_join\": true,", 1);
        *page = Behaviour::page(slow);
    });
    let media = Media::new(dir.path());
    let listing = media.list(&page(link)).await.unwrap();
    let recipe = &listing.choice("video-720-mp4").unwrap().recipe;
    let work = tempfile::tempdir_in(dir.path()).unwrap();
    let held = work.path().join("media.temp.mkv");
    tokio::select! {
        result = media.download(order(&listing.link, recipe, work.path()), |_| {}) => {
            panic!("it should still run: {result:?}");
        }
        () = async {
            while !held.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    // On Windows, a program that still runs would keep its file.
    let gone = async {
        while fs::remove_dir_all(work.path()).is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), gone).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!work.path().exists());
}

#[tokio::test]
async fn says_what_is_wrong() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let media = Media::new(dir.path());
    let list = async |page: &Page| media.list(page).await.map(|listing| listing.title.clone());

    let plain = server.add("/plain", Behaviour::page("<html>"));
    assert_eq!(list(&page(plain.clone())).await, Err(Error::NothingFound));
    let locked = json!({"stand_in_error": "[a] b: This video is DRM protected"});
    let locked = server.add("/locked", Behaviour::page(locked.to_string()));
    assert_eq!(list(&page(locked)).await, Err(Error::Protected));
    let busy = Behaviour {
        expired: Some(503),
        ..Behaviour::new(1)
    };
    let busy = server.add("/busy", busy);
    let problem = list(&page(busy)).await.unwrap_err();
    assert!(matches!(problem, Error::Temporary(_)), "{problem:?}");
    for bad in ["file:///etc/passwd", "--version", "", "ftp://a.com/"] {
        assert_eq!(list(&page(bad.into())).await, Err(Error::NothingFound));
    }

    // The page is unknown, but its player plays a link of its own.
    let video = Page {
        media_url: Some(add_video(&server)),
        ..page(plain)
    };
    assert_eq!(list(&video).await, Ok("Clip".into()));
}

fn stream(kind: StreamKind, links: &[String]) -> Stream {
    Stream {
        kind,
        links: links.to_vec(),
        size: Some(1000),
        referer: Some("http://player.test/".into()),
        origin: Some("http://player.test".into()),
        user_agent: Some("Firefox".into()),
    }
}

/// Lists what a player on an unknown page loaded, and downloads the first choice.
async fn download_streams(
    server: &TestServer,
    media: &Media,
    streams: Vec<Stream>,
) -> Result<Vec<u8>, Error> {
    let page = Page {
        streams,
        title: Some(" Episode 1 ".into()),
        ..page(server.add("/player", Behaviour::page("<html>")))
    };
    let listing = media.list(&page).await?;
    assert_eq!(listing.title, "Episode 1");
    assert_eq!(listing.referer.as_deref(), Some("http://player.test/"));
    let choice = &listing.choices[0];
    assert_eq!(choice.extension, "mp4");
    // As it is stored with the download.
    let recipe = serde_json::to_string(&choice.recipe).unwrap();
    let recipe: Recipe = serde_json::from_str(&recipe).unwrap();
    assert_eq!(recipe, choice.recipe);
    let work = tempfile::tempdir().unwrap();
    let order = Order {
        referer: listing.referer.as_deref(),
        ..order(&listing.link, &recipe, work.path())
    };
    let file = media.download(order, |_| {}).await?;
    Ok(fs::read(file).unwrap())
}

/// How a piece in the oldest format begins: each of its packets has the same mark.
fn transport() -> Vec<u8> {
    let mut start = vec![0; 189];
    (start[0], start[188]) = (0x47, 0x47);
    start
}

/// Adds files that begin like those of a video, and returns all of them together.
fn add_pieces(server: &TestServer, start: &[u8], paths: &[String]) -> Vec<u8> {
    let mut all = Vec::new();
    for (path, number) in paths.iter().zip(0..) {
        let piece = [start, &[number; 900]].concat();
        server.add(path, Behaviour::contents(piece.clone()));
        all.extend(piece);
    }
    all
}

#[tokio::test]
async fn videos_in_pieces_are_put_together() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let media = Media::new(dir.path());
    let link = |path: &str| server.url(path);
    let links = |paths: &[String]| paths.iter().map(|path| link(path)).collect::<Vec<_>>();
    let get = async |streams| download_streams(&server, &media, streams).await;

    // A list with the pieces is all that yt-dlp needs.
    let list = stream(StreamKind::Playlist, &[add_video(&server)]);
    let joined = all(&server, &["/v", "/a"]);
    assert!(get(vec![list]).await.unwrap() == joined);

    // Only a few of them were seen, and the last one tells where they end.
    let times = ["0", "0.2", "0.4", "0.6", "0.8", "1", "1.2"];
    let paths = times.map(|time| format!("/get?v=5&t={time}"));
    let whole = add_pieces(&server, &transport(), &paths);
    let seen = stream(StreamKind::Pieces, &links(&paths[1..4]));
    assert!(get(vec![seen]).await.unwrap() == whole);
    let told = &server.stats(&paths[6]).requests[0].headers;
    assert_eq!(told["referer"], "http://player.test/");
    assert_eq!(told["origin"], "http://player.test");
    assert_eq!(told["user-agent"], "Firefox");

    // These need the start of the file before them.
    let start = [String::from("/a/start.mp4")];
    let whole = add_pieces(&server, b"\0\0\0\x18ftyp", &start);
    let paths: Vec<String> = (1..=40)
        .map(|number| format!("/a/{number:03}.m4s"))
        .collect();
    let whole = [whole, add_pieces(&server, b"\0\0\0\x18moof", &paths)].concat();
    let other = server.add("/b.mp4", Behaviour::contents(*b"\0\0\0\x18ftypother"));
    let seen = vec![
        stream(StreamKind::Pieces, &[other]),
        stream(StreamKind::Pieces, &links(&start)),
        stream(StreamKind::Pieces, &links(&paths[17..20])),
    ];
    assert!(get(seen.clone()).await.unwrap() == whole);
    assert_eq!(get(seen[2..].to_vec()).await, Err(Error::NothingFound));

    // Parts of one file, where either the header or the link says which one.
    let file = [String::from("/file.mp4")];
    let whole = add_pieces(&server, b"\0\0\0\x18ftyp", &file);
    let parts = stream(StreamKind::File, &[link("/file.mp4?r=0.2718281828")]);
    assert!(get(vec![parts]).await.unwrap() == whole);
    let parts = [0, 300].map(|from| link(&format!("/file.mp4?a=1&range={from}-{}", from + 299)));
    let parts = Stream {
        size: Some(300),
        ..stream(StreamKind::Pieces, &parts)
    };
    assert!(get(vec![parts]).await.unwrap() == whole);
}

#[tokio::test]
async fn pieces_that_make_no_sense_are_refused() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    oxihaul_stand_in::install(dir.path(), &[Helper::YtDlp, Helper::Ffmpeg]);
    let media = Media::new(dir.path());
    let links = |start: &str| [1, 2, 3].map(|number| server.url(&format!("{start}{number}")));
    let get = async |start: &str| {
        let seen = stream(StreamKind::Pieces, &links(start));
        download_streams(&server, &media, vec![seen]).await
    };
    let add = |path: &str, start: &[u8]| {
        let piece = [start, &[7; 900]].concat();
        server.add(path, Behaviour::contents(piece));
    };
    // This server has an answer to every number.
    add("/endless", &transport());
    assert_eq!(get("/endless?n=").await, Err(Error::NothingFound));
    assert!(server.stats("/endless").requests.len() < 60);
    // Nobody but the player can read these.
    for number in 1..4 {
        add(&format!("/scrambled/{number}"), b"\x99");
    }
    assert_eq!(get("/scrambled/").await, Err(Error::NothingFound));
    // Each link worked once, for the player.
    for number in 1..4 {
        add(&format!("/once/{number}"), &transport());
        let path = format!("/once/{number}");
        server.change(&path, |file| file.requests_left = Some(0));
    }
    assert_eq!(get("/once/").await, Err(Error::NothingFound));
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn tar_xz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let options = lzma_rust2::XzOptions::default();
    let mut tar = tar::Builder::new(lzma_rust2::XzWriter::new(Vec::new(), options).unwrap());
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn pack(helper: Helper, files: &[(&str, &[u8])]) -> Vec<u8> {
    if helper.file().unwrap().archive.ends_with(".zip") {
        zip(files)
    } else {
        tar_xz(files)
    }
}

/// Publishes a release and returns the path of its archive.
fn publish(server: &TestServer, helper: Helper, tag: &str, archive: Vec<u8>) -> String {
    let file = helper.file().unwrap();
    let (project, sums) = match helper {
        Helper::YtDlp => ("yt-dlp/yt-dlp", "SHA2-256SUMS".to_owned()),
        Helper::Ffmpeg => ("yt-dlp/FFmpeg-Builds", "checksums.sha256".to_owned()),
        Helper::Deno => ("denoland/deno", format!("{}.sha256sum", file.archive)),
    };
    let archive = Behaviour::contents(archive);
    let sum = archive.sha256();
    let list = match helper {
        Helper::Deno => format!(
            "\r\nAlgorithm : SHA256\r\nHash : {}\r\n",
            sum.to_uppercase()
        ),
        _ => format!("{}  other.zip\n{sum}  {}\n", "0".repeat(64), file.archive),
    };
    let releases = format!("/{project}/releases");
    let page = server.add(&format!("{releases}/tag/{tag}"), Behaviour::page("news"));
    let latest = Behaviour {
        redirect: Some(page),
        ..Behaviour::new(0)
    };
    server.add(&format!("{releases}/latest"), latest);
    server.add(
        &format!("{releases}/download/{tag}/{sums}"),
        Behaviour::page(list),
    );
    let path = format!("{releases}/download/{tag}/{}", file.archive);
    server.add(&path, archive);
    path
}

#[tokio::test]
async fn gets_helpers_only_if_they_are_the_published_ones() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("helpers");
    let media = Media::with_server(dir.path(), server.url("").trim_end_matches('/'));
    let get = async |helpers: &[Helper]| {
        let mut fetch = media.fetch(helpers.to_vec());
        let end = fetch.wait_for(|fetch| !matches!(fetch, Fetch::Running { .. }));
        end.await.unwrap().clone()
    };
    let program = |helper: Helper| helper.program();
    let entries = || fs::read_dir(&folder).map_or(0, Iterator::count);

    assert!(matches!(get(&[Helper::YtDlp]).await, Fetch::Failed(_)));
    let name = program(Helper::YtDlp);
    let first = pack(
        Helper::YtDlp,
        &[(name, b"one"), ("_internal/base_library.zip", b"x")],
    );
    let path = publish(&server, Helper::YtDlp, "2026.12.12", first.clone());
    let mut damaged = first;
    damaged[20] ^= 1;
    let whole = server.behaviour(&path);
    server.add(&path, Behaviour::contents(damaged));
    assert!(matches!(get(&[Helper::YtDlp]).await, Fetch::Failed(_)));
    assert_eq!(entries(), 0, "nothing of it is left");
    server.add(&path, whole);
    assert_eq!(get(&[Helper::YtDlp]).await, Fetch::Done);
    let found = media.helpers().find(Helper::YtDlp).unwrap();
    assert_eq!(found.version.as_deref(), Some("2026.12.12"));
    assert_eq!(fs::read(&found.program).unwrap(), b"one");
    assert!(found.program.with_file_name("_internal").is_dir());

    let check = async || {
        let mut updates = media.check();
        let end = updates.wait_for(|updates| *updates != Updates::Checking);
        end.await.unwrap().clone()
    };
    // Nothing to say about programs that aren't there.
    assert_eq!(check().await, Updates::Known(vec![]));

    // The same version isn't downloaded twice.
    assert_eq!(get(&[Helper::YtDlp]).await, Fetch::Done);
    assert_eq!(server.stats(&path).requests.len(), 1);

    let second = pack(Helper::YtDlp, &[(name, b"two")]);
    let path = publish(&server, Helper::YtDlp, "2027.01.01", second);
    assert_eq!(check().await, Updates::Known(vec![Helper::YtDlp]));
    assert!(server.stats(&path).requests.is_empty(), "only looked");
    if Helper::Ffmpeg.file().is_some() {
        let name = program(Helper::Ffmpeg);
        let inside = format!("ffmpeg-master/bin/{name}");
        let player = inside.replace("/ffmpeg", "/ffplay");
        let files: [(&str, &[u8]); 3] = [
            (&inside, b"joins"),
            (&player, b"plays"),
            ("ffmpeg-master/LICENSE.txt", b"GPL"),
        ];
        publish(
            &server,
            Helper::Ffmpeg,
            "latest",
            pack(Helper::Ffmpeg, &files),
        );
        assert_eq!(get(&[Helper::Ffmpeg]).await, Fetch::Done);
        let found = media.helpers().find(Helper::Ffmpeg).unwrap();
        assert_eq!(fs::read(&found.program).unwrap(), b"joins");
        let files = fs::read_dir(found.program.parent().unwrap()).unwrap();
        assert_eq!(files.count(), 1);
    }
    let engine = pack(Helper::Deno, &[(program(Helper::Deno), b"js")]);
    publish(&server, Helper::Deno, "v2.9.10", engine);
    assert_eq!(get(&[Helper::YtDlp, Helper::Deno]).await, Fetch::Done);
    assert_eq!(*media.updates().borrow(), Updates::Known(vec![]));
    let new = media.helpers().find(Helper::YtDlp).unwrap();
    assert_eq!(fs::read(&new.program).unwrap(), b"two");
    assert!(found.program.exists(), "the old one may still run");
    media.helpers().clean_up();
    assert!(!found.program.exists());
    assert!(new.program.exists());

    // An archive that writes elsewhere is refused.
    let bad = pack(Helper::Deno, &[("../../outside", b"x")]);
    publish(&server, Helper::Deno, "v3.0.0", bad);
    let before = entries();
    assert!(matches!(get(&[Helper::Deno]).await, Fetch::Failed(_)));
    assert_eq!(entries(), before);
    assert!(!dir.path().join("outside").exists());
}

/// Makes short clips with the real FFmpeg, offers them as different players do, and
/// checks what the real yt-dlp makes of them. Set `OXIHAUL_TEST_PROGRAMS` to a folder
/// with the programs, as Oxihaul keeps them in its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the real programs"]
async fn real_programs_put_pieces_together() {
    let programs = std::env::var_os("OXIHAUL_TEST_PROGRAMS").expect("set OXIHAUL_TEST_PROGRAMS");
    let media = Media::new(Path::new(&programs));
    let ffmpeg = media.helpers().find(Helper::Ffmpeg).unwrap().program;
    let ffprobe = ffmpeg.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    let clips = tempfile::tempdir().unwrap();
    let make = |arguments: &str| {
        let input = "-v error -f lavfi -i testsrc2=size=640x360:rate=25:duration=12 \
                     -f lavfi -i sine=duration=12 -c:v libx264 -g 50 -c:a aac";
        let status = Command::new(&ffmpeg)
            .args(input.split_whitespace())
            .args(arguments.split_whitespace())
            .current_dir(clips.path())
            .status();
        assert!(status.unwrap().success());
    };
    make(
        "-f dash -seg_duration 2 -init_seg_name start-$RepresentationID$.mp4 \
          -media_seg_name p$RepresentationID$-$Number%03d$.m4s dash.mpd",
    );
    make("-f hls -hls_time 2 -hls_list_size 0 -hls_segment_filename t%d.ts hls.m3u8");
    make("-map 0:v video.mp4");
    make("-map 1:a sound.m4a");

    let server = TestServer::start().await;
    for entry in fs::read_dir(clips.path()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        let kind = match path.extension().unwrap().to_str().unwrap() {
            "mpd" => "application/dash+xml",
            "m3u8" => "application/vnd.apple.mpegurl",
            _ => "video/mp4",
        };
        let file = Behaviour {
            content_type: Some(kind.into()),
            ..Behaviour::contents(fs::read(&path).unwrap())
        };
        // The same pieces again, for a player that counts seconds.
        if let Some(number) = name
            .strip_prefix('t')
            .and_then(|name| name.strip_suffix(".ts"))
        {
            let time = number.parse::<f64>().unwrap() / 5.0;
            server.add(&format!("/get?t={time}"), file.clone());
        }
        server.add(&format!("/{name}"), file);
    }

    let pieces = |links: &[&str]| {
        let links: Vec<String> = links.iter().map(|link| server.url(link)).collect();
        stream(StreamKind::Pieces, &links)
    };
    let one = |kind, link: &str| stream(kind, &[server.url(link)]);
    for (name, streams) in [
        ("a DASH list", vec![one(StreamKind::Playlist, "/dash.mpd")]),
        ("an HLS list", vec![one(StreamKind::Playlist, "/hls.m3u8")]),
        (
            "pieces with a start, and sound of their own",
            vec![
                // Alike, except for the numbers.
                pieces(&["/start-0.mp4", "/start-1.mp4"]),
                pieces(&["/p0-002.m4s", "/p1-002.m4s", "/p0-003.m4s", "/p1-003.m4s"]),
            ],
        ),
        (
            "pieces that are named by their time",
            vec![pieces(&["/get?t=0.2", "/get?t=0.4", "/get?t=0.6"])],
        ),
        (
            "parts of two files",
            vec![
                one(StreamKind::File, "/video.mp4"),
                one(StreamKind::File, "/sound.m4a"),
            ],
        ),
    ] {
        let start = std::time::Instant::now();
        let data = download_streams(&server, &media, streams).await;
        let file = clips.path().join("result.mp4");
        fs::write(
            &file,
            data.unwrap_or_else(|error| panic!("{name}: {error}")),
        )
        .unwrap();
        println!("{name}: {:?}", start.elapsed());
        let output = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-of",
                "json",
                "-show_streams",
                "-show_format",
            ])
            .arg(&file)
            .output()
            .unwrap();
        let found: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let kinds: Vec<_> = (0..2)
            .map(|number| found["streams"][number]["codec_type"].as_str())
            .collect();
        assert_eq!(kinds, [Some("video"), Some("audio")], "{name}: {found}");
        assert_eq!(found["streams"][0]["height"], 360, "{name}");
        let length: f64 = found["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((11.9..12.2).contains(&length), "{name}: {length}");
        // All of it can be played.
        let output = Command::new(&ffmpeg)
            .args(["-v", "error", "-xerror", "-i"])
            .arg(&file)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
    }
}
