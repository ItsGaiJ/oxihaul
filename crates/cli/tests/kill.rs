//! Kills downloads at random moments, again and again, and checks that nothing
//! is lost or damaged. This is the "Done when" test of stage 1.
//!
//! Set `OXIHAUL_KILL_SEED` to repeat a run.

mod common;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::Place;
use oxihaul_test_server::{Behaviour, TestServer};
use rusqlite::{Connection, OpenFlags};

const KILLS: usize = 50;

fn random() -> fastrand::Rng {
    let seed = std::env::var("OXIHAUL_KILL_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or_else(|| fastrand::u64(..));
    println!("OXIHAUL_KILL_SEED={seed}");
    fastrand::Rng::with_seed(seed)
}

fn start(place: &Place, args: &[&str]) -> Child {
    place
        .command(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Start and length of every piece the database claims to have.
fn claims(place: &Place) -> Vec<(u64, u64)> {
    let path = place.data_dir().join("oxihaul.db");
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    db.busy_timeout(Duration::from_secs(10)).unwrap();
    let mut query = db.prepare("SELECT start, written FROM segments").unwrap();
    query
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
        .unwrap()
        .map(|claim| claim.map(|(start, written)| (start as u64, written as u64)))
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Compares every byte the database claims to have with the real file. Returns
/// how many there are.
fn check_claims(place: &Place, part: &Path, file: &Behaviour) -> u64 {
    let mut total = 0;
    for (start, written) in claims(place) {
        if written == 0 {
            continue;
        }
        let mut data = vec![0; written as usize];
        let mut part = File::open(part).unwrap();
        part.seek(SeekFrom::Start(start)).unwrap();
        part.read_exact(&mut data).unwrap();
        assert!(
            data == file.read(start, data.len()),
            "the database claims bytes {start}+{written}, but they are wrong"
        );
        total += written;
    }
    total
}

#[tokio::test(flavor = "multi_thread")]
async fn survives_fifty_kills() {
    let mut random = random();
    let place = Place::new();
    let server = TestServer::start().await;
    let size = 48 * 1024 * 1024 + 12_345;
    let file = Behaviour {
        // Slow enough that it can't finish before the last kill.
        speed: Some(40_000),
        ..Behaviour::new(size)
    };
    let link = server.add("/big.bin", file.clone());
    let checksum = file.sha256();
    let folder = place.files();
    let folder = folder.to_str().unwrap();
    let (added, output) = place.run(&[
        "add",
        &link,
        "--queue",
        "--dir",
        folder,
        "--checksum",
        &checksum,
    ]);
    assert!(added, "{output}");

    let part = place.files().join("big.bin.part");
    let mut saved = 0;
    let mut rounds_with_progress = 0;
    for round in 1..=KILLS {
        let mut child = start(&place, &["resume", "1"]);
        if round % 2 == 0 {
            // Any moment, often before there is anything to save.
            sleep(Duration::from_millis(random.u64(20..1000)));
        } else {
            // Any moment after new progress was saved, however slow the disk is.
            let give_up = Instant::now() + Duration::from_secs(20);
            while claims(&place).iter().map(|claim| claim.1).sum::<u64>() <= saved {
                assert!(Instant::now() < give_up, "round {round}: nothing was saved");
                sleep(Duration::from_millis(50));
            }
            sleep(Duration::from_millis(random.u64(0..1000)));
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "round {round}: the download ended before it was killed"
        );
        child.kill().unwrap();
        child.wait().unwrap();

        let now = check_claims(&place, &part, &file);
        assert!(now >= saved, "round {round}: progress went back");
        rounds_with_progress += usize::from(now > saved);
        saved = now;
    }
    println!("{KILLS} kills, {rounds_with_progress} with new progress, {saved} of {size} saved");
    assert!(rounds_with_progress >= KILLS / 2);

    let saved_pieces = claims(&place);
    let requests = server.stats("/big.bin").requests.len();
    server.change("/big.bin", |file| file.speed = None);
    let (done, output) = place.run(&["resume", "1"]);
    assert!(done, "{output}");
    assert_eq!(place.names(), ["big.bin"]);
    for request in &server.stats("/big.bin").requests[requests..] {
        let range = request.headers["range"].strip_prefix("bytes=").unwrap();
        let (first, last) = range.split_once('-').unwrap();
        let (first, last): (u64, u64) = (first.parse().unwrap(), last.parse().unwrap());
        for &(start, written) in &saved_pieces {
            assert!(
                last < start || first >= start + written,
                "bytes {range} were fetched again"
            );
        }
    }

    let mut data = Vec::new();
    let mut finished = File::open(place.files().join("big.bin")).unwrap();
    finished.read_to_end(&mut data).unwrap();
    assert_eq!(data.len() as u64, size);
    assert!(
        data == file.read(0, data.len()),
        "the finished file is damaged"
    );
}

/// Small files spend most of their time starting and finishing, so these kills
/// hit the moments between creating, renaming and recording a file.
#[tokio::test(flavor = "multi_thread")]
async fn survives_kills_while_starting_and_finishing() {
    let mut random = random();
    let place = Place::new();
    let server = TestServer::start().await;
    let file = Behaviour::new(3_000_000);
    let link = server.add("/small.bin", file.clone());
    let folder = place.files();
    let folder = folder.to_str().unwrap();
    let mut kills = 0;
    let count = 8;
    for id in 1..=count {
        let (added, output) = place.run(&["add", &link, "--queue", "--dir", folder]);
        assert!(added, "{output}");
        let id = id.to_string();
        for _ in 0..5 {
            let mut child = start(&place, &["resume", &id]);
            sleep(Duration::from_millis(random.u64(20..700)));
            if child.try_wait().unwrap().is_some() {
                break;
            }
            child.kill().unwrap();
            child.wait().unwrap();
            kills += 1;
        }
        let (done, output) = place.run(&["resume", &id]);
        assert!(done || output.contains("already finished"), "{output}");
    }
    println!("{kills} kills");
    let names = place.names();
    assert_eq!(names.len(), count, "{names:?}");
    for name in names {
        let data = std::fs::read(place.files().join(&name)).unwrap();
        assert!(data == file.read(0, 3_000_000), "{name} is damaged");
    }
}
