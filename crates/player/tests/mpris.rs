//! The media controls on Linux, through a real D-Bus session bus: the player registers as an
//! MPRIS player, shows what plays, and a `PlayPause` call from another program reaches
//! playback (with the fake audio output).
//!
//! It needs a session bus of its own, so it is ignored by default; CI runs it with
//! `dbus-run-session -- cargo test -p rustmusic --test mpris -- --ignored`.

#![cfg(all(unix, not(target_os = "macos")))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustmusic_core::library::{FileInfo, track_from};
use rustmusic_player::media::{
    self, MediaCommand, NowPlaying, OsMediaControls, SystemMediaControls,
};
use rustmusic_player::playback::{Playback, Status};
use rustmusic_player::queue::Rng;
use rustmusic_player::testing::FakeOutput;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedValue;

const PATH: &str = "/org/mpris/MediaPlayer2";

fn proxy<'a>(connection: &'a Connection, name: &'a str, interface: &'a str) -> Proxy<'a> {
    zbus::blocking::proxy::Builder::new(connection)
        .destination(name)
        .unwrap()
        .path(PATH)
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .unwrap()
}

/// Waits until `condition` holds, publishing what plays meanwhile.
fn wait(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs a D-Bus session bus of its own: run it under dbus-run-session"]
fn the_player_is_an_mpris_player_and_play_pause_reaches_playback() {
    let mut controls = OsMediaControls::start(None, Arc::new(|| {}), None, None)
        .expect("the media controls are set up on the session bus");
    println!("media controls: set up ({})", controls.description());
    let name = format!("org.mpris.MediaPlayer2.{}", media::DBUS_NAME);
    assert!(
        controls.description().ends_with(&name),
        "{}",
        controls.description()
    );

    // It is listed as an MPRIS player, under its name.
    let connection = Connection::session().unwrap();
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
    let names: Vec<String> = bus
        .list_names()
        .unwrap()
        .into_iter()
        .map(|name| name.to_string())
        .collect();
    assert!(names.contains(&name), "{names:?}");
    let root = proxy(&connection, &name, "org.mpris.MediaPlayer2");
    assert_eq!(
        root.get_property::<String>("Identity").unwrap(),
        "RustMusic"
    );
    let player = proxy(&connection, &name, "org.mpris.MediaPlayer2.Player");

    // A track plays: the system sees its title and that it plays.
    let (output, log) = FakeOutput::with_log();
    let mut playback = Playback::new(Box::new(output), Rng::new(1));
    let info = FileInfo {
        title: Some("Polar Night".to_owned()),
        artist: Some("Aurora Fields".to_owned()),
        album: Some("Northern Lights".to_owned()),
        duration_ms: Some(200_000),
        ..FileInfo::default()
    };
    let track = track_from(Path::new("/music/polar-night.flac"), 1, &info);
    playback.play_list(vec![Arc::new(track)], 0);
    controls.publish(NowPlaying::of(&playback).as_ref());
    wait("the playing state", || {
        player
            .get_property::<String>("PlaybackStatus")
            .is_ok_and(|status| status == "Playing")
    });
    let metadata: HashMap<String, OwnedValue> = player.get_property("Metadata").unwrap();
    let title =
        String::try_from(metadata.get("xesam:title").unwrap().try_clone().unwrap()).unwrap();
    assert_eq!(title, "Polar Night");
    let length = i64::try_from(metadata.get("mpris:length").unwrap().try_clone().unwrap()).unwrap();
    assert_eq!(length, 200_000_000, "in microseconds");

    // Another program presses play/pause.
    let _: () = player.call("PlayPause", &()).unwrap();
    let mut received = Vec::new();
    wait("the PlayPause call", || {
        received.extend(controls.poll());
        !received.is_empty()
    });
    assert_eq!(received, [MediaCommand::Toggle]);
    for command in &received {
        assert!(media::apply(command, &mut playback));
    }
    assert_eq!(playback.status(), Status::Paused);
    assert_eq!(
        std::mem::take(&mut log.lock().unwrap().calls),
        ["start polar-night.flac", "pause"]
    );
    controls.publish(NowPlaying::of(&playback).as_ref());
    wait("the paused state", || {
        player
            .get_property::<String>("PlaybackStatus")
            .is_ok_and(|status| status == "Paused")
    });

    // Next and Play arrive too.
    let _: () = player.call("Next", &()).unwrap();
    let _: () = player.call("Play", &()).unwrap();
    let mut received = Vec::new();
    wait("Next and Play", || {
        received.extend(controls.poll());
        received.len() >= 2
    });
    assert_eq!(received, [MediaCommand::Next, MediaCommand::Play]);

    // When the player goes, so does its name.
    drop(controls);
    wait("the name to go", || {
        !bus.list_names()
            .unwrap()
            .iter()
            .any(|owned| owned.as_str() == name)
    });
}
