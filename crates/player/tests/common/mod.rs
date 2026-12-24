//! What the interface tests and the screenshots share: Flacora's state filled by hand, as
//! its extensions would fill it (the tests never run an extension and never go online).

#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// An extension as Flacora would have installed it (it has no program: nothing is ever run).
pub fn extension(manifest: serde_json::Value) -> flacora::store::Installed {
    flacora::store::Installed {
        manifest: serde_json::from_value(manifest).unwrap(),
        dir: PathBuf::from("/nowhere"),
    }
}

/// A job of the download queue in `status`.
pub fn job(
    id: u64,
    extension: &flacora::store::Installed,
    status: flacora::jobs::Status,
    title: &str,
    artist: &str,
) -> flacora::jobs::Job {
    flacora::jobs::Job {
        id,
        url: format!("https://tidal.com/browse/track/{id}"),
        original_url: format!("https://tidal.com/browse/track/{id}"),
        lookup_file: None,
        service: flacora::services::detect("tidal.com"),
        extension: extension.clone(),
        picks: Vec::new(),
        attempts: Default::default(),
        output: PathBuf::new(),
        layout: flacora::output::Layout::default(),
        auto_tag: false,
        staging: None,
        status,
        title: Some(title.to_owned()),
        artist: Some(artist.to_owned()),
        album: None,
        quality: Some("24-bit · 96 kHz".to_owned()),
        stage: None,
        progress: None,
        cover: None,
        log: Vec::new(),
        saved: Vec::new(),
        fallback_saved: Vec::new(),
        show_log: false,
        handle: None,
        cancelling: false,
        finished: None,
        links: Vec::new(),
        choices: Vec::new(),
        batch_service: None,
        resolved: None,
    }
}

/// Fills Flacora with extensions, a queue in every state, a history and a catalog result, as
/// after a while of use. `downloads` is where the history's files are.
pub fn fill_flacora(app: &mut flacora::app::App, downloads: &Path) {
    use flacora::jobs::Status;
    use flacora::store::ExtensionStatus;
    use serde_json::json;

    let quality = json!([{
        "key": "quality",
        "label": "Quality",
        "default": "cd",
        "choices": [
            {"value": "cd", "label": "CD FLAC (16-bit)"},
            {"value": "hires", "label": "Hi-Res FLAC (24-bit)"}
        ],
        "args": []
    }]);
    let services = ["Tidal", "Qobuz", "Deezer", "Amazon Music"];
    let hosts = ["tidal.com", "qobuz.com", "deezer.com", "music.amazon.com"];
    app.installed = vec![
        extension(json!({
            "id": "lrclib", "name": "LRCLIB", "version": "1.0.1", "kind": "lyrics",
            "description": "Synced lyrics from lrclib.net", "executable": {}, "args": []
        })),
        extension(json!({
            "id": "lucida", "name": "Lucida", "version": "1.0.4", "kind": "downloader",
            "description": "lucida.to", "services": services, "hosts": hosts,
            "executable": {}, "args": [], "options": quality
        })),
        extension(json!({
            "id": "odesli", "name": "Odesli", "version": "1.0.2", "kind": "resolver",
            "description": "Finds a track on the other services",
            "hosts": ["open.spotify.com", "music.apple.com"], "executable": {}, "args": []
        })),
        extension(json!({
            "id": "qobuz-web", "name": "Qobuz Web", "version": "1.0.3", "kind": "metadata",
            "description": "Catalog and tags from qobuz.com", "catalog": true,
            "hosts": ["qobuz.com"], "executable": {}, "args": []
        })),
        extension(json!({
            "id": "squigly", "name": "Squigly", "version": "1.0.1", "kind": "downloader",
            "description": "squigly.app", "services": ["Tidal"], "hosts": ["tidal.com"],
            "executable": {}, "args": []
        })),
        extension(json!({
            "id": "tidal-web", "name": "Tidal Web", "version": "1.0.3", "kind": "metadata",
            "description": "Catalog and tags from tidal.com", "catalog": true,
            "hosts": ["tidal.com"], "executable": {}, "args": []
        })),
    ];
    let lucida = app.installed[1].clone();
    app.extension_status = [
        ("lrclib", ExtensionStatus::Online),
        (
            "lucida",
            ExtensionStatus::Services(vec!["Tidal".to_owned(), "Qobuz".to_owned()]),
        ),
        ("qobuz-web", ExtensionStatus::Degraded),
        (
            "squigly",
            ExtensionStatus::Offline("The site answered with HTTP 503.".to_owned()),
        ),
        ("tidal-web", ExtensionStatus::Online),
    ]
    .into_iter()
    .map(|(id, status)| (id.to_owned(), status))
    .collect();
    app.extension_versions = flacora::extension_updates::parse(
        br#"{"schema_version": 1, "extensions": {"lucida": {"version": "1.0.5"}}}"#,
    )
    .unwrap();
    app.extension_update_check = flacora::extension_updates::CheckState::Ready;

    // Covers, as Flacora keeps them: by the path of their file in its cache.
    let cover = |app: &mut flacora::app::App, index: usize| {
        let key = format!("cover-{index}.png");
        let bytes = rustmusic_player::fixture::cover_bytes(
            40.0 + 47.0 * index as f32,
            index,
            160,
            image::ImageFormat::Png,
        )
        .unwrap();
        app.load_image(key.clone(), bytes);
        Some(key)
    };

    // The queue: a job in every state. Paused, so that the queued one is never started.
    app.queue_paused = true;
    let mut running = job(1, &lucida, Status::Running, "Polar Night", "Aurora Fields");
    running.stage = Some("Downloading".to_owned());
    running.progress = Some(0.62);
    running.cover = cover(app, 0);
    let mut starting = job(
        2,
        &lucida,
        Status::Running,
        "Glass Harbour",
        "Aurora Fields",
    );
    starting.stage = Some("Starting".to_owned());
    starting.cover = cover(app, 1);
    let mut queued = job(3, &lucida, Status::Queued, "Neon Rain", "The Velvet Hours");
    queued.quality = None;
    let mut choosing = job(
        4,
        &app.installed[2].clone(),
        Status::Choosing,
        "Sandstorm",
        "Dune Riders",
    );
    choosing.service = None;
    choosing.quality = None;
    choosing.choices = ["tidal.com", "qobuz.com"]
        .into_iter()
        .map(|host| flacora::jobs::Choice {
            service: flacora::services::detect(host).unwrap(),
            url: format!("https://{host}/track/4"),
            downloader: "lucida".to_owned(),
            downloader_name: "Lucida".to_owned(),
        })
        .collect();
    let mut failed = job(
        5,
        &lucida,
        Status::Failed("The service did not answer in time. Try again in a moment.".to_owned()),
        "Slow Dance",
        "The Velvet Hours",
    );
    failed.show_log = true;
    failed.attempts.connection = true;
    failed.log = [
        "Resolving https://tidal.com/browse/track/5",
        "Asking lucida.to for the track",
        "Waiting for the download to be prepared (1/3)",
        "Waiting for the download to be prepared (2/3)",
        "error: the service did not answer in time",
    ]
    .map(str::to_owned)
    .to_vec();
    let file = |name: &str| {
        let path = downloads.join(name);
        std::fs::create_dir_all(downloads).unwrap();
        std::fs::write(&path, b"").unwrap();
        path.to_string_lossy().into_owned()
    };
    let mut done = job(6, &lucida, Status::Done, "Golden Hour", "Marigold");
    done.saved = vec![file("Marigold - Golden Hour.flac")];
    done.cover = cover(app, 2);
    let mut cancelled = job(
        7,
        &lucida,
        Status::Cancelled,
        "Taxi Lights",
        "The Velvet Hours",
    );
    cancelled.cover = cover(app, 3);
    app.jobs = vec![running, starting, queued, choosing, failed, done, cancelled];
    app.next_job = 8;

    // The history, newest first; the last file is gone.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let tracks = [
        ("Golden Hour", "Marigold", "Golden Hour", "Tidal", 40),
        (
            "Polar Night",
            "Aurora Fields",
            "Northern Lights",
            "Tidal",
            4_000,
        ),
        (
            "Glass Harbour",
            "Aurora Fields",
            "Northern Lights",
            "Tidal",
            4_100,
        ),
        (
            "Last Call",
            "The Velvet Hours",
            "Midnight Avenue",
            "Qobuz",
            90_000,
        ),
        (
            "Night Bus",
            "The Velvet Hours",
            "Midnight Avenue",
            "Qobuz",
            90_500,
        ),
        (
            "Second Coffee",
            "Office Hours",
            "Night Shift",
            "Deezer",
            400_000,
        ),
        (
            "Loading Dock",
            "Office Hours",
            "Night Shift",
            "Deezer",
            400_200,
        ),
        (
            "Quiet Floor",
            "Office Hours",
            "Night Shift",
            "Deezer",
            1_300_000,
        ),
    ];
    app.history = tracks
        .into_iter()
        .enumerate()
        .map(|(index, (title, artist, album, service, age))| {
            let name = format!("{artist} - {title}.flac");
            let path = if index + 1 == tracks.len() {
                downloads.join(name).to_string_lossy().into_owned()
            } else {
                file(&name)
            };
            flacora::library::Entry {
                title: title.to_owned(),
                artist: artist.to_owned(),
                album: album.to_owned(),
                service: service.to_owned(),
                extension: "Lucida".to_owned(),
                quality: if index % 3 == 0 {
                    "24-bit · 96 kHz"
                } else {
                    "16-bit · 44.1 kHz"
                }
                .to_owned(),
                url: format!("https://tidal.com/browse/track/{}", 100 + index),
                files: vec![path],
                cover: cover(app, index + 4),
                date: now - age,
            }
        })
        .collect();
    // The details of the second file, as Flacora reads them.
    let inspected = app.history[1].files[0].clone();
    app.track_specs.insert(
        inspected.clone(),
        Some(flacora::library::TrackSpecs {
            path: inspected,
            size_bytes: 48_234_112,
            sample_rate: Some(96_000),
            bits_per_sample: Some(24),
            channels: Some(2),
            duration_secs: Some(254),
            cover_summary: None,
            tags: [
                ("Title", "Polar Night"),
                ("Artist", "Aurora Fields"),
                ("Album", "Northern Lights"),
                ("Date", "2021"),
                ("ISRC", "NOABC2100012"),
            ]
            .map(|(label, value)| (label.to_owned(), value.to_owned()))
            .to_vec(),
        }),
    );

    // A catalog result: tracks, then what opens.
    let item = |kind: &str, title: &str, detail: &str, index: usize| -> flacora::catalog::Item {
        serde_json::from_value(json!({
            "kind": kind, "title": title, "detail": detail,
            "url": format!("https://tidal.com/browse/{kind}/{index}"),
        }))
        .unwrap()
    };
    app.catalog.select_provider("tidal-web".to_owned());
    app.catalog.input.text = "night".to_owned();
    let items = vec![
        item("track", "Polar Night", "Aurora Fields · 4:14", 1),
        item("track", "Night Bus", "The Velvet Hours · 3:02", 2),
        item("track", "Night Shift", "Office Hours · 5:40", 3),
        item("album", "Night Shift", "Office Hours · 2023 · 18 tracks", 4),
        item(
            "album",
            "Northern Lights",
            "Aurora Fields · 2021 · 9 tracks",
            5,
        ),
        item("artist", "Nightfall Collective", "", 6),
    ];
    app.catalog.selected = items.iter().take(2).map(|item| item.url.clone()).collect();
    app.catalog.result = Some(flacora::catalog::ResultPage {
        title: "Results for “night”".to_owned(),
        note: "6 results from Tidal".to_owned(),
        items,
        next: Some("https://tidal.com/search?q=night&page=2".to_owned()),
        artwork: None,
        sections: Vec::new(),
    });
}
