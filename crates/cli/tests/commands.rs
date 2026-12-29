//! Uses the command line the way a person would.

mod common;

use std::thread::sleep;
use std::time::{Duration, Instant};

use common::Place;
use oxihaul_test_server::{Behaviour, TestServer};

#[tokio::test(flavor = "multi_thread")]
async fn add_list_and_remove() {
    let place = Place::new();
    let server = TestServer::start().await;
    let file = Behaviour::new(2_000_000);
    let link = server.add("/a.bin", file.clone());
    let folder = place.files();
    let folder = folder.to_str().unwrap();

    assert!(place.run(&["list"]).1.contains("No downloads."));
    let (done, output) = place.run(&["add", &link, &link, "--dir", folder]);
    assert!(done, "{output}");
    assert_eq!(place.names(), ["a (1).bin", "a.bin"]);
    let (_, output) = place.run(&["list"]);
    assert_eq!(output.matches("Done").count(), 2, "{output}");
    assert!(output.contains("1.9 MiB of 1.9 MiB"), "{output}");

    let (_, output) = place.run(&["add", &link, "--queue", "--name", "b.bin", "--dir", folder]);
    assert!(output.contains("3: added"), "{output}");
    assert!(place.run(&["list"]).1.contains("Queued"));

    assert!(place.run(&["remove", "1", "3"]).0);
    assert!(place.run(&["remove", "2", "--delete-file"]).0);
    assert_eq!(place.names().len(), 1);
    assert!(place.run(&["list"]).1.contains("No downloads."));
    let (worked, output) = place.run(&["remove", "1"]);
    assert!(!worked && output.contains("no download 1"), "{output}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_from_another_window_and_resume() {
    let place = Place::new();
    let server = TestServer::start().await;
    let file = Behaviour {
        speed: Some(100_000),
        ..Behaviour::new(8_000_000)
    };
    let link = server.add("/a.bin", file.clone());
    let folder = place.files();
    std::fs::create_dir_all(place.data_dir()).unwrap();
    let log = place.data_dir().join("add.log");
    let output = std::fs::File::create(&log).unwrap();
    let mut child = place
        .command(&["add", &link, "--dir", folder.to_str().unwrap()])
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap();
    let give_up = Instant::now() + Duration::from_secs(20);
    while !place.run(&["list"]).1.contains("Downloading") {
        let stopped = child.try_wait().unwrap().is_some();
        assert!(
            !stopped && Instant::now() < give_up,
            "the download never started: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        sleep(Duration::from_millis(100));
    }
    let (worked, output) = place.run(&["resume", "1"]);
    assert!(!worked && output.contains("already running"), "{output}");

    let (paused, output) = place.run(&["pause", "--all"]);
    assert!(paused, "{output}");
    assert!(!child.wait().unwrap().success());
    assert!(place.run(&["list"]).1.contains("Paused"));

    server.change("/a.bin", |file| file.speed = None);
    let (done, output) = place.run(&["resume", "--all", "--limit", "0"]);
    assert!(done, "{output}");
    let data = std::fs::read(place.files().join("a.bin")).unwrap();
    assert!(data == file.read(0, 8_000_000));
}

#[tokio::test(flavor = "multi_thread")]
async fn explains_what_to_do_next() {
    let place = Place::new();
    let server = TestServer::start().await;
    let expired = Behaviour {
        expired: Some(403),
        ..Behaviour::new(1000)
    };
    let link = server.add("/a.bin", expired);
    let folder = place.files();
    let folder = folder.to_str().unwrap();
    let (worked, output) = place.run(&["add", &link, "--dir", folder]);
    assert!(!worked && output.contains("resume 1 --link"), "{output}");
    assert!(!output.contains(&link), "links stay private: {output}");

    let link = server.add("/b.bin", Behaviour::new(1000));
    let (worked, output) = place.run(&["resume", "1", "--link", &link]);
    assert!(worked, "{output}");

    let wrong = "ab".repeat(32);
    let (worked, output) = place.run(&["add", &link, "--checksum", &wrong, "--dir", folder]);
    assert!(!worked && output.contains("resume 2 --restart"), "{output}");
    assert!(!place.run(&["add", "file:///a"]).0);
    assert!(!place.run(&["add", &link, "--limit", "fast"]).0);
}
