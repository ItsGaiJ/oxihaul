//! Finds what JDownloader finds, and asks a real server about it.
//!
//! `pages/README.md` says where the lists come from.

use std::collections::BTreeMap;
use std::sync::Mutex;

use oxihaul_grabber::{Checker, Found, Group, Page, Status, Url};
use oxihaul_test_server::{Behaviour, TestServer};
use regex::Regex;

const PAGES: [(&str, &str, &str); 5] = [
    (
        "1-listing",
        include_str!("pages/1-listing.html"),
        include_str!("pages/1-listing.txt"),
    ),
    (
        "2-gallery",
        include_str!("pages/2-gallery.html"),
        include_str!("pages/2-gallery.txt"),
    ),
    (
        "3-scripts",
        include_str!("pages/3-scripts.html"),
        include_str!("pages/3-scripts.txt"),
    ),
    (
        "4-forum",
        include_str!("pages/4-forum.html"),
        include_str!("pages/4-forum.txt"),
    ),
    (
        "5-assets",
        include_str!("pages/5-assets.html"),
        include_str!("pages/5-assets.txt"),
    ),
];

/// The links in a list and their groups. `true` for those that only Oxihaul finds.
fn expected(list: &str) -> BTreeMap<&str, (&str, bool)> {
    list.lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (group, link) = line.split_once(' ').unwrap();
            let ours = group.strip_prefix('+');
            (link, (ours.unwrap_or(group), ours.is_some()))
        })
        .collect()
}

/// What JDownloader keeps without a plugin for the site: `DirectHTTP.java` wants one
/// of these types at the end of the address, or right before a `?`.
fn jdownloader_keeps(link: &str) -> bool {
    let types = "3gp 7zip 7z abr ac3 ace aiff aifc aif ai au avi avif appimage apk azw3 azw adf asc \
                 ape bin ass bmp bat bz2 cbr csv cab cbz ccf chm cr2 cso cue cpio cvd chd dta deb \
                 diz divx djvu dlc dmg dms doc docx dot dx2 eps epub exe ff flv flac f4v gsd gif gpg \
                 gz hqx iwd idx iso ipa ipsw java jar jpe?g jp2 load lha lzh m2ts m4v m4a md5 midi? \
                 mkv mp2 mo3 mp3 mp4 mobi mov movie mpeg mpe mpg mpq msi msu msp mv mws nfo npk nsf \
                 oga ogg ogm ogv otrkey par2 pak pkg png pdf pptx? ppsx? ppz pdb pot psd ps qt rmvb \
                 rm rar ra rev rnd rpm run rsdf reg rtf shnf sh ssa smi sig sub srt snd sfv sfx swf \
                 swc sid sit tar tgz tiff? ts txt viv vivo vob vtt webm webp wav wad wmv wma wpt xla \
                 xls xpi xtm zeno zip [r-z]\\d{2} c\\d{2,4} _?[_a-z]{2} \\d{1,4}$";
    let types = types.split_whitespace().collect::<Vec<_>>().join("|");
    let rule = format!(r"(?i)^https?://[^/]+/.*\.(?:{types})(?:\.\d{{1,4}})?(?:\?|$|;)");
    Regex::new(&rule).unwrap().is_match(link)
}

fn found_in(html: &str) -> Vec<Found> {
    Page::read(&Url::parse("http://site.test/dir/page").unwrap(), html).found
}

#[test]
fn finds_what_jdownloader_finds() {
    for (name, html, list) in PAGES {
        let expected = expected(list);
        let found = found_in(html);
        let groups: BTreeMap<_, _> = found
            .iter()
            .map(|found| (found.url.as_str(), format!("{:?}", found.group)))
            .collect();
        assert_eq!(groups.len(), found.len(), "{name}: something came twice");
        for (link, (group, ours)) in &expected {
            assert_eq!(
                groups.get(link).map(String::as_str),
                Some(*group),
                "{name}: {link}"
            );
            assert!(
                *ours || jdownloader_keeps(link),
                "{name}: JDownloader doesn't take {link}"
            );
        }
        // Nothing is missing from the list, and the rest is only pages.
        for found in &found {
            let link = found.url.as_str();
            assert!(
                expected.contains_key(link) || !(found.is_file() || jdownloader_keeps(link)),
                "{name}: {link} isn't in the list"
            );
        }
    }
}

#[test]
fn never_offers_what_changes_something_or_cannot_be_opened() {
    for (_, html, _) in PAGES {
        for found in found_in(html) {
            let link = found.url.as_str();
            assert!(link.starts_with("http://"), "{link}");
            for wrong in ["delete.php", "void(0)", "$%7B", "...", "/page", "%22"] {
                assert!(!link.contains(wrong), "{link}");
            }
        }
    }
}

#[test]
fn the_name_that_a_page_wants_is_kept() {
    let found = found_in(PAGES[1].1);
    let flac = found.iter().find(|found| found.kind() == "flac").unwrap();
    assert!(flac.named);
    assert_eq!(flac.name, "Waves at night.flac");
    assert_eq!(flac.site(), "site.test");
}

/// Asks about the files on a server, in their order.
async fn check(links: &[String], page: Option<&str>) -> Vec<Status> {
    let page = page.map(|page| Url::parse(page).unwrap());
    let checker = Checker::new(page, Some("Browser/1")).unwrap();
    let links = links.iter().map(|link| Url::parse(link).unwrap());
    let told = Mutex::new(BTreeMap::new());
    checker
        .check_all(links.enumerate().collect(), |number, status| {
            assert!(told.lock().unwrap().insert(number, status).is_none());
        })
        .await;
    told.into_inner().unwrap().into_values().collect()
}

fn ready(size: u64) -> Status {
    Status::Ready {
        size: Some(size),
        name: None,
        group: Group::Other,
    }
}

#[tokio::test]
async fn asks_for_the_size_without_getting_the_file() {
    let server = TestServer::start().await;
    let named = Behaviour {
        content_disposition: Some("attachment; filename=\"b.mp4\"".into()),
        content_type: Some("video/mp4".into()),
        ..Behaviour::new(5 << 30)
    };
    let links = [
        server.add("/a.zip", Behaviour::new(1 << 40)),
        server.add("/get", named),
        server.add(
            "/no-head",
            Behaviour {
                refuses_head: true,
                ..Behaviour::new(1000)
            },
        ),
        server.add(
            "/hidden",
            Behaviour {
                hide_size: true,
                ranges: false,
                ..Behaviour::new(1000)
            },
        ),
        server.add("/empty", Behaviour::new(0)),
        server.add(
            "/moved",
            Behaviour {
                redirect: Some("/a.zip".into()),
                ..Behaviour::new(1)
            },
        ),
    ];
    let page = server.url("/page?secret=1");
    let statuses = check(&links, Some(&page)).await;
    assert_eq!(statuses[0], ready(1 << 40));
    assert_eq!(
        statuses[1],
        Status::Ready {
            size: Some(5 << 30),
            name: Some("b.mp4".into()),
            group: Group::Video,
        }
    );
    assert_eq!(statuses[2], ready(1000));
    assert!(matches!(statuses[3], Status::Ready { size: None, .. }));
    assert!(matches!(statuses[4], Status::Ready { .. }));
    assert_eq!(statuses[5], ready(1 << 40));

    let asked = &server.stats("/a.zip").requests[0];
    assert_eq!(asked.method, "HEAD");
    assert_eq!(asked.headers["user-agent"], "Browser/1");
    assert_eq!(asked.headers["referer"], page);
    assert!(!asked.headers.contains_key("cookie"));
    // Only the first byte, if at all.
    let sent: u64 = ["/a.zip", "/get", "/no-head"]
        .iter()
        .map(|path| server.stats(path).bytes_sent)
        .sum();
    assert_eq!(sent, 1);
}

#[tokio::test]
async fn says_why_a_file_is_not_available() {
    let server = TestServer::start().await;
    let status = |status| Behaviour {
        expired: Some(status),
        ..Behaviour::new(10)
    };
    let links = [
        server.add("/page.zip", Behaviour::page("<p>Sold out</p>")),
        server.add("/login", status(403)),
        server.add("/gone", status(410)),
        server.url("/never-there"),
        server.add("/broken", status(500)),
        "http://127.0.0.1:1/".into(),
    ];
    assert_eq!(
        check(&links, None).await,
        [
            Status::Page,
            Status::Refused,
            Status::Missing,
            Status::Missing,
            Status::Failed(500),
            Status::Unreachable,
        ]
    );
}

#[tokio::test]
async fn asks_a_few_at_a_time_and_stops_when_asked_to() {
    let server = TestServer::start().await;
    let links: Vec<_> = (0..40)
        .map(|number| {
            let busy = Behaviour {
                expired: Some(429),
                ..Behaviour::new(1)
            };
            server.add(&format!("/{number}"), busy)
        })
        .collect();
    let statuses = check(&links, None).await;
    assert!(statuses.iter().all(|status| *status == Status::Busy));
    let asked = (0..40).map(|number| server.stats(&format!("/{number}")).requests.len());
    let asked = asked.sum::<usize>();
    assert!((1..=8).contains(&asked), "{asked}");
}

#[tokio::test]
async fn a_page_on_the_internet_cannot_reach_the_local_network() {
    let server = TestServer::start().await;
    let links = [server.add("/router", Behaviour::new(10))];
    let statuses = check(&links, Some("http://site.test/")).await;
    assert_eq!(statuses, [Status::Private]);
    assert!(server.stats("/router").requests.is_empty());
}

#[tokio::test]
async fn reads_a_page_whose_link_was_pasted() {
    let server = TestServer::start().await;
    let html = "<title>Files</title><a href=b.zip>b</a>";
    server.add("/new/page", Behaviour::page(html));
    let old = server.add(
        "/old",
        Behaviour {
            redirect: Some("/new/page".into()),
            ..Behaviour::new(1)
        },
    );
    let checker = Checker::new(None, None).unwrap();
    let fetch = |link: &str| Url::parse(link).unwrap();
    let page = checker.fetch(&fetch(&old), None).await.unwrap().unwrap();
    assert_eq!(page.title, "Files");
    assert_eq!(page.found.len(), 1);
    assert_eq!(page.found[0].url.as_str(), server.url("/new/b.zip"));

    // A file isn't downloaded to look inside.
    let file = server.add("/big.zip", Behaviour::new(1 << 40));
    assert!(checker.fetch(&fetch(&file), None).await.unwrap().is_none());
    assert!(server.stats("/big.zip").bytes_sent < 64 << 20);

    let gone = checker.fetch(&fetch(&server.url("/no")), None).await;
    assert_eq!(gone.unwrap_err(), Status::Missing);
}

#[tokio::test]
async fn cookies_stay_on_their_site() {
    let (own, other) = (TestServer::start().await, TestServer::start().await);
    let elsewhere = other.add("/page", Behaviour::page("<a href=a.zip>a</a>"));
    let moved = Behaviour {
        redirect: Some(elsewhere),
        ..Behaviour::new(1)
    };
    let link = Url::parse(&own.add("/go", moved)).unwrap();
    let checker = Checker::new(None, None).unwrap();
    let page = checker.fetch(&link, Some("s=1")).await.unwrap().unwrap();
    assert_eq!(page.found.len(), 1);
    assert_eq!(own.stats("/go").requests[0].headers["cookie"], "s=1");
    let asked = &other.stats("/page").requests[0].headers;
    assert!(!asked.contains_key("cookie"));
}
