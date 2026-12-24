# RustMusic

<img src="assets/icon.png" alt="RustMusic icon" width="128">

**Your music, on your computer. Nothing in the way.**

RustMusic is a desktop music player for the music files you already have. Choose a folder, and
your albums, artists and tracks are there, ready to play. No account. No subscription. It works
offline.

See it on its website: **[lilvoxa.github.io/RustMusic](https://lilvoxa.github.io/RustMusic/)**

- **It looks the part.** Panes of liquid glass float over your covers and take on the colour
  of the music. It stays light: about 20 MB for 10,000 tracks, besides what the graphics
  driver takes.
- **It finds your music.** Point it at a folder. It reads everything inside and keeps up as
  files change.
- **It gets new music.** [Flacora](#flacora), a lossless downloader, is built in, with its
  extensions.
- **It stays current.** RustMusic [updates itself](#updates) and tells you when a new version
  is ready.
- **It fits your system.** Media keys, the system's media panel and your
  [Discord](#discord) profile all show what plays.
- **It can serve.** The same program runs a small local HTTP server:
  [`rustmusic --server`](#the-server).

![The home page of RustMusic in the dark theme: glass panes over the page, the albums played and added last, and the floating player](docs/screenshots/home.png)

The albums in the screenshots are generated sample data.

## Contents

- [Download](#download)
- [Open it the first time](#open-it-the-first-time)
- [Using the player](#using-the-player)
- [Flacora](#flacora)
- [Audio formats](#audio-formats)
- [Covers and what goes online](#covers-and-what-goes-online)
- [Updates](#updates)
- [Discord](#discord)
- [Where your files are](#where-your-files-are)
- [Known limits](#known-limits)
- [The server](#the-server)
- [Build from source](#build-from-source)
- [Development](#development)
- [Licence and credits](#licence-and-credits)

## Download

| System                           | File                                       |
| -------------------------------- | ------------------------------------------ |
| Windows 10 or 11, x64            | `RustMusic-<version>-windows-x64.exe`      |
| macOS 11 or later, Apple Silicon | `RustMusic-<version>-macos-arm64.dmg`      |
| macOS 11 or later, Intel         | `RustMusic-<version>-macos-x64.dmg`        |
| Linux, x64 (Intel or AMD)        | `RustMusic-<version>-linux-x64.AppImage`   |
| Linux, arm64                     | `RustMusic-<version>-linux-arm64.AppImage` |

Get them on the [releases page](https://github.com/LilVoxa/RustMusic/releases/latest). Each
file is the whole program: nothing to unpack, nothing to install. GitHub shows the SHA-256
checksum of each file.

**Already have a RustMusic numbered 3.x to 6.x?** The project started again at 0.1.0. Those
players take 0.1.0 for an older version and do not update themselves to it: download the latest
version by hand once, and it updates itself from then on. Your settings, queue and covers are
kept.

## Open it the first time

Keep RustMusic in a folder your user can write to (Downloads, Desktop, your home folder, or
Applications on macOS), so it can update itself. The programs are not signed with a paid
certificate, so Windows and macOS warn you once.

### Windows

1. Double-click `RustMusic-<version>-windows-x64.exe`.
2. If Windows shows "Windows protected your PC", click **More info**, then **Run anyway**.

Nothing is installed. To remove RustMusic, delete the file.

### macOS

1. Open the disk image and drag `RustMusic.app` onto Applications. Eject the disk image.
2. Open the app. macOS refuses the first time:
   - **macOS 15 and later:** close the warning, then open **System Settings**,
     **Privacy & Security**, and click **Open Anyway**.
   - **macOS 14 and earlier:** Control-click the app, choose **Open**, then **Open** again.

Open it from Applications, not from the disk image: from there it cannot update itself. In a
terminal, `xattr -dr com.apple.quarantine /Applications/RustMusic.app` does the same as step 2.

### Linux

```sh
chmod +x RustMusic-<version>-linux-x64.AppImage
./RustMusic-<version>-linux-x64.AppImage
```

- **FUSE.** An AppImage mounts itself with FUSE. If it cannot, install it
  (`sudo apt install libfuse2` on Debian and Ubuntu) or add `--appimage-extract-and-run`.
- **System.** glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later), with what
  every desktop has: ALSA, a Vulkan or OpenGL driver, X11 or Wayland, and Fontconfig. On a
  minimal Debian or Ubuntu system:

  ```sh
  sudo apt install libasound2 libvulkan1 mesa-vulkan-drivers libegl1 libgl1-mesa-dri \
    libx11-6 libxcursor1 libxrandr2 libxi6 libxkbcommon-x11-0 libwayland-client0 libfontconfig1
  ```

  (On Ubuntu 24.04 and later the sound package is `libasound2t64`.)
- **Good to know.** The AppImage adds no menu entry, and it updates itself only when started as
  the AppImage file.

## Using the player

![An album page while it plays, in the dark theme: the cover with the title, artist, genre and year beside it, the track list, and the queue open on the right](docs/screenshots/album-playing.png)

### Your library

- **Choose your folder.** On the first start, click **Choose music folder…** and pick it.
  RustMusic reads the folder and everything inside it. The next start shows your library at
  once.
- **It keeps up.** Add, change or remove files, and the library follows a few seconds later,
  without interrupting what plays. Folders that cannot be watched (network shares, very large
  libraries on Linux) are checked every 10 minutes instead. **Rescan** in Settings checks now.
- **Home** shows what you played and added last, the tracks you play most, and your artists.
  Under **Library** are **Recently Added**, **Artists**, **Albums** and **Tracks**, a table
  you can sort by any column.
- **Tabs.** The **+** in the title bar opens another tab. A middle click (or Ctrl and a click,
  Cmd on macOS) opens an album or an artist in a tab behind. Each tab keeps its page and its
  way back. Up to 12, until you close the window.
- **Albums and artists come from your tags.** A track without an album tag is in no album, but
  still in Tracks and on its artist's page. "Recently added" follows the files' modification
  times.
- **Unreadable files are left out.** The sidebar says how many, and shows which and why.

### Playing

- **Play.** Double-click a track, or select it and press Enter. The rest of its list (the
  album, the artist, the table, the search results) is queued after it.
- **The floating player** sits at the bottom of every page: shuffle, previous, play or pause,
  next and repeat, then the track with its cover, then the volume and the queue. Click the
  artist or the album to go there. Click or drag the thin line to move in the track.
- **The queue.** The queue button opens **Playing Next**. Drag rows to reorder them, remove
  one with its cross, or **Clear** everything after the current track.
- **The track menu.** The three dots on any track (or a right click) offer **Play**,
  **Play Next**, **Add to Queue**, **Go to Album**, **Go to Artist** and **Show in Explorer**
  (**Show in Finder** on macOS).
- **Shuffle and repeat.** Shuffle keeps the current track and mixes the rest. Repeat cycles
  through off, all and one.
- **Search.** Type into the field at the top of the sidebar, or press Ctrl+F (Cmd+F on macOS)
  first. Any part of a title or a name matches, and case is ignored.

![The search page with results for "night": an album and the matching tracks](docs/screenshots/search.png)

### Keyboard and media keys

| Key                     | What it does                                        |
| ----------------------- | --------------------------------------------------- |
| Space                   | Play or pause                                       |
| Enter                   | Play the selected track                             |
| Left, Right             | Move the volume or the position, once it is focused |
| Ctrl+F (Cmd+F on macOS) | Search                                              |
| Ctrl+T (Cmd+T on macOS) | Open a tab                                          |
| Ctrl+W (Cmd+W on macOS) | Close the tab                                       |
| Ctrl+Tab                | The next tab (with Shift, the one before)           |
| Escape                  | Close the open menu, or go back                     |
| Mouse back button       | Go back                                             |

The play, next and previous keys of your keyboard or headset control RustMusic even when its
window is hidden, and the system's media panel shows the track with its cover:

- **Windows:** the System Media Transport Controls.
- **macOS:** Now Playing in Control Centre. The keys go to the app that played sound last.
- **Linux:** MPRIS over D-Bus (`org.mpris.MediaPlayer2.rustmusic`). It needs a session bus and
  a desktop that passes media keys to MPRIS players, as GNOME and KDE Plasma do. `playerctl`
  works too.

### Settings

**Settings**, at the bottom of the sidebar, holds the music folder, the online extras, updates,
Discord, the theme (dark or light), the play history and the credits. **Reduce transparency**
paints solid panes instead of glass, for a calmer look or an older graphics card (RustMusic also
uses less glass by itself when the card does not keep up). RustMusic remembers your settings,
the window's size and place, and the queue: at the next start the track you were on is there,
paused where you left it.

## Flacora

**Flacora** in the sidebar is a download center inside RustMusic, built on the real
[Flacora](https://github.com/spotbye/Flacora) engine. Five tabs:

- **Downloads.** Paste track or collection links and follow the queue: pause it, retry, cancel.
  Each track comes in the best quality there is. When an extension fails, the next one is tried.
  A finished download plays in RustMusic at once.
- **Catalog.** Search a service or paste a link. Show only tracks, albums, playlists or
  artists. Download a track, or a whole album or playlist, with one click.
- **Library.** Everything you downloaded: play it, show it in its folder, inspect the file, add
  lyrics or metadata, export the list, download it again.
- **Extensions.** RustMusic comes with all 27 of Flacora's extensions, and an update of
  RustMusic updates them too. One you remove stays removed. Add others by dropping a `.fext`
  package on the window; more are on [Rentry](https://rentry.org/flacora).
- **Settings.** Where downloads go, how files and folders are named, which extension serves
  each service, and how many downloads run at once.

Out of the box:

- **Downloads land in your music folder**, in a folder per artist and album, so they appear in
  your library by themselves. Until a music folder is chosen, they go to `Music/Flacora`.
- **Best quality first.** Each extension starts on the best quality it offers. Change it where
  you paste links, or in the extension's options.
- **Every row works the same way**: one button for the usual action, a **more** menu (or a
  right click) for the rest, and a notice above the player with **Undo** where it applies.

Flacora only downloads what your extensions and their services permit. Keep to the services'
terms and to copyright law. Flacora needs no music service account, although an extension can
have its own requirements.

## Audio formats

| Plays                                                                                   | Listed, but cannot be played yet                                     |
| --------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| MP3, FLAC, WAV, AIFF, Ogg Vorbis, AAC (`.aac`), and MP4 audio with AAC or ALAC (`.m4a`) | Opus, Speex (`.spx`), WavPack (`.wv`), Monkey's Audio (`.ape`), Musepack (`.mpc`) |

The decoders are built in: nothing else to install. Tracks that cannot be played appear in a
fainter colour and are skipped. WMA files are not listed.

## Covers and what goes online

An album's cover comes from the first of these that has one:

1. **The picture inside a music file** of the album.
2. **An image in the same folder** named `cover`, `folder`, `front` or `album` (`jpg`, `jpeg`,
   `png` or `webp`).
3. **The Cover Art Archive**, when "Find missing album covers online" is on. It is on by
   default.

For step 3, RustMusic sends the album's artist and name to
[MusicBrainz](https://musicbrainz.org), then downloads the cover from the
[Cover Art Archive](https://coverartarchive.org). That is all it sends: no file, no path,
nothing about your computer. No key, no account.

- A cover is looked for only when an album without one appears on screen. Scanning never uses
  the network.
- Covers found online are kept on your computer (up to 200 MB). Nothing is ever written into
  your music files.
- Switch it off in **Settings**, and RustMusic makes no request for covers.

## Updates

A few seconds after it starts, and every six hours while it stays open, RustMusic asks GitHub
for the latest release. If there is a newer one, it downloads it, checks it, and puts it in place. Nothing restarts by itself: a
small notice offers **Restart now** or **Later**.

- **What is contacted.** Only GitHub, with the program's name and version, as for any visit.
  No account, no token, nothing about your music or your computer.
- **How the download is checked.** It must be a published release with a plain version number,
  the file made for your system, at most 512 MB, exactly the size GitHub lists, with the
  SHA-256 checksum GitHub shows. The new program must answer `--version` with the new version
  before it replaces anything. If anything fails, your player stays as it was.
- **What the checks cannot tell.** Whether the release was published by the right person: an
  update trusts the RustMusic repository exactly as a manual download does.
- **Switch it off** in **Settings** ("Update automatically"). **Check now** still works.
- **From a terminal.** `rustmusic --update` updates without opening the window. It exits with
  0 when up to date or updated, 2 when GitHub could not be asked, 1 when a new version could
  not be installed.

When RustMusic cannot install a new version itself, it says so and offers
**Open the releases page**. This happens when:

- its folder cannot be written by your user;
- on macOS, it was opened from Downloads or from the disk image (move it to Applications);
- on Linux, it was not started from its AppImage;
- it was built for a system other than the five published ones.

## Discord

While a track plays, your Discord profile can show "Listening to RustMusic" with the cover,
the title, the artist and the time played. It is on by default.

- **Who sees it.** Whoever can see your activity under Discord's own privacy settings.
- **What it needs.** The Discord desktop program, running and signed in on the same computer.
  RustMusic talks only to that program. No account, token or key is used.
- **The cover.** Discord shows pictures from the web, so with online covers on, RustMusic looks
  the album up as it does for missing covers. An album the Cover Art Archive does not have
  shows the RustMusic logo.
- **Switch it off** in **Settings** ("Show what I'm listening to on Discord"). What Discord
  shows is cleared at once.

## Where your files are

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Settings, queue, play history, window | `%APPDATA%\RustMusic\config\` | `~/Library/Application Support/RustMusic/` | `~/.config/rustmusic/` |
| Library cache and covers found online | `%LOCALAPPDATA%\RustMusic\cache\` | `~/Library/Caches/RustMusic/` | `~/.cache/rustmusic/` |
| Flacora's extensions, settings and history | `%LOCALAPPDATA%\RustMusic\data\flacora\` | `~/Library/Application Support/RustMusic/flacora/` | `~/.local/share/rustmusic/flacora/` |

The settings are in `settings.json`, the queue in `queue.json`, the play history in
`history.json` and the window in `window.ron`. The play history (how often and when last each
track was heard for 30 seconds, or for half of a short one) never leaves your computer, and
**Clear play history** in Settings empties it.
On Linux, `$XDG_CONFIG_HOME` and `$XDG_CACHE_HOME` replace `~/.config` and `~/.cache` when they
are set. The cache can be deleted at any time: it is rebuilt. A damaged settings or queue file
is ignored, and RustMusic starts with the defaults.

## Known limits

- One music folder at a time. No playlists, no tag editing, no equalizer.
- Sound goes to the default device; it cannot be chosen.
- Opus, Speex, WavPack, Monkey's Audio and Musepack files are listed but cannot be played.
- Search shows at most 100 tracks.
- Right-to-left names (Hebrew, Arabic) read correctly but are aligned to the left.
- No build for Windows on ARM or for 32-bit systems. You can
  [build one yourself](#build-from-source); it only reports new versions.
- On Linux under Wayland, the window's position is not restored, and the window may show a
  generic icon.
- The glass needs a graphics card that Vulkan, DirectX 12 or Metal can use. Without one, the
  panes are solid.
- The programs are not notarized: Windows and macOS warn on the first start.

## The server

`rustmusic --server` turns the same program into a small local music server, for your own
client or your scripts. It serves a folder's tracks, albums and artists as JSON, its covers as
images, and its audio so that a browser can play and seek. It opens no window, plays nothing
and writes nothing to disk. The player does not need it.

```sh
./RustMusic-<version>-linux-x64.AppImage --server      # Linux
RustMusic.app/Contents/MacOS/rustmusic --server        # macOS
.\RustMusic-<version>-windows-x64.exe --server         # Windows
```

It logs `RustMusic 0.1.2 listening on http://127.0.0.1:8080` and runs until you stop it. No
setting is required. Then:

```sh
curl -G http://127.0.0.1:8080/tracks --data-urlencode "path=/home/me/Music"
```

### Routes

Every route answers `GET`. Answers are JSON with `snake_case` names, except `/cover` (an image)
and `/stream` (the audio file).

| Route          | Parameters                           | Answer                                                         |
| -------------- | ------------------------------------ | -------------------------------------------------------------- |
| `/`            | none                                 | A welcome message and the version.                             |
| `/health`      | none                                 | `{"status": "ok", "version": "0.1.2", "online": true}`         |
| `/tracks`      | `path`: folder                       | The folder's tracks, and the files that could not be read.     |
| `/albums`      | `path`: folder                       | The same, grouped by album.                                    |
| `/artists`     | `path`: folder                       | The same, grouped by artist.                                   |
| `/search`      | `path`: folder; `query`: text        | Matching tracks, albums and artists.                           |
| `/cover`       | `path`: audio file                   | The file's cover, from the same sources as the player.         |
| `/stream`      | `path`: audio file                   | The file itself, with `Range` support.                         |
| `/lookup`      | `path`: audio file                   | Details of the track from MusicBrainz.                         |
| `/favicon.ico` | none                                 | The RustMusic icon.                                            |

`path` is an absolute path, or one relative to the library root when one is set. URL-encode it
(`curl -G --data-urlencode` does). Folder routes read the folder and all its sub-folders.

A track looks like this:

```json
{
  "id": "4f1d2c7a9b03e5d8",
  "path": "/home/me/Music/Daft Punk/Discovery/01 One More Time.flac",
  "title": "One More Time",
  "artist": "Daft Punk",
  "album": "Discovery",
  "album_artist": "Daft Punk",
  "track_number": 1,
  "disc_number": 1,
  "year": 2001,
  "genre": "House",
  "duration_ms": 320357,
  "bitrate_kbps": 1011,
  "sample_rate_hz": 44100,
  "channels": 2,
  "format": "flac",
  "size_bytes": 40489012,
  "stream_url": "/stream?path=…",
  "cover_url": "/cover?path=…",
  "lookup_url": "/lookup?path=…"
}
```

- `/tracks` answers `{"tracks": […], "skipped": […]}`; each skipped file has a `path` and a
  `reason`. `/albums` and `/artists` answer `albums` or `artists` instead, each holding full
  track objects (an artist also has `loose_tracks`, its tracks without an album).
- Missing tags are `null`. A missing title becomes the file name.
- An `id` is a hash of the track's path, the album's identity or the artist's name: the same on
  every run, and different once a file moves or a tag changes.
- An error is `{"message": "…"}` with status 400 (bad or missing parameter), 403 (outside the
  library root, refused `Host`, or online extras off), 404 (nothing there), 502 (MusicBrainz
  unreachable) or 500.

To play a track in a browser:

```html
<audio controls src="http://127.0.0.1:8080/stream?path=%2Fhome%2Fme%2FMusic%2Fsong.mp3"></audio>
```

### Settings

Settings are environment variables, or lines in a `.env` file in the folder the server starts
in. All are optional. [`.env.example`](.env.example) and `rustmusic --server --help` list them.

| Name                        | Default                 | Meaning                                                    |
| --------------------------- | ----------------------- | ---------------------------------------------------------- |
| `RUSTMUSIC_HOST`            | `127.0.0.1`             | Address to listen on.                                      |
| `RUSTMUSIC_PORT`            | `8080`                  | Port to listen on.                                         |
| `RUSTMUSIC_ALLOWED_ORIGINS` | `http://localhost:3000` | Origins allowed by CORS, separated by commas.              |
| `RUSTMUSIC_LIBRARY_ROOT`    | unset                   | When set, only this folder and what is inside can be read. |
| `RUSTMUSIC_ONLINE`          | `true`                  | `false` turns off every outgoing request.                  |
| `RUST_LOG`                  | `info`                  | `error`, `warn`, `info`, `debug` or `trace`.               |

### Worth knowing

- **Private by default.** The server listens on `127.0.0.1`: only programs on the same computer
  reach it, and requests with a foreign `Host` header are refused. It has **no
  authentication**. If you open it to a network (`RUSTMUSIC_HOST=0.0.0.0`), set a library root
  and use a firewall.
- **Online extras.** Only `/cover` (as a last resort) and `/lookup` use the internet, and only
  when asked. They send text from the tags to MusicBrainz, at most one request per second, and
  nothing else. Results are kept in memory only.
- **How albums are built.** As in the player: tracks with the same album name and album artist
  are one album, even across folders (`CD1`, `CD2`). Without an album-artist tag, tracks of one
  folder with the same album name are one album. An album with several track artists and no
  album artist is by `Various Artists`.
- **Fast the second time.** Tags are cached in memory while a file's size and time stay the
  same. The first scan of a large library can take a while: give your client a generous
  timeout.

## Build from source

You need Rust 1.100 or later ([rustup](https://rustup.rs)). On Linux, the player also needs the
ALSA development files and `pkg-config` (`sudo apt install libasound2-dev pkg-config`).

```sh
git clone https://github.com/LilVoxa/RustMusic.git
cd RustMusic
cargo build --release --locked --workspace
./target/release/rustmusic            # the player
./target/release/rustmusic --server   # the server, in the same program
./target/release/rustmusic-server     # the server alone, with no window or sound library
```

| Folder          | Package            | What it is                                                        |
| --------------- | ------------------ | ----------------------------------------------------------------- |
| `crates/core`   | `rustmusic-core`   | Scanning, tags, albums and artists, covers, the online lookups.   |
| `crates/server` | `rustmusic-server` | The HTTP server.                                                  |
| `crates/player` | `rustmusic`        | The player, written with [egui](https://github.com/emilk/egui), [liquid-rust](https://crates.io/crates/liquid-rust) and [rodio](https://github.com/RustAudio/rodio). |
| `vendor/flacora` | `flacora`         | Flacora's engine, with its own licence.                           |

`docs` is the website, plain HTML that GitHub Pages serves as it is.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The tests need no internet and no real music: they generate their own library, and use a fake
sound output, a fake GitHub and a fake Discord. Three of them are run apart:

```sh
# The update from start to end, against a fake GitHub
cargo test --locked -p rustmusic --features update-test-hooks --test update
# The media controls on Linux, on a D-Bus session bus of their own
dbus-run-session -- cargo test --locked -p rustmusic --test mpris -- --ignored
# Screenshots of every screen, into SCREENSHOT_DIR (or target/screenshots)
cargo test --locked -p rustmusic --test screenshots -- --ignored --nocapture
```

`cargo run -p rustmusic -- --self-test` opens the real window on a small generated library,
visits the pages and exits with status 0 when everything worked.

The memory, processor and graphics use of the real window can be measured scene by scene, on a
generated library of any size. The same program took the pictures of this page:

```sh
cargo run -p rustmusic --example measure --features measure-hooks -- target/measure 10000 8 home playing
```

On GitHub, `ci.yml` runs the checks and tests on every push. `release.yml` builds, tests and
checks the five release files, each on its own system. Pushing a tag that is exactly the
workspace version (for example `0.1.0`) publishes the release, with that version's section of
`CHANGELOG.md` as its notes.

### Version numbers

RustMusic follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). What the numbers
promise covers the server's routes, parameters and JSON answers, the command-line options and
their exit statuses, the environment variables, the settings and data files, and the programs a
release contains.

- **Major:** something in that list is removed, renamed or changed so that what worked before
  stops working.
- **Minor:** something is added, and everything that worked before still does. A large feature is
  a minor version too.
- **Patch:** fixes and small visual corrections only.

Before 1.0.0, a minor version may also change or remove something in that list; the changelog
says so.

The look of the player and the Rust code of the crates (which are not published) are not part of
the promise.

## Licence and credits

RustMusic is released under the [MIT License](LICENSE).

- The interface font is [Inter](https://rsms.me/inter/), by the Inter Project Authors, under
  the SIL Open Font License 1.1 (`assets/fonts/Inter-LICENSE.txt`).
- The download center is [Flacora](https://github.com/spotbye/Flacora), by the Flacora project
  contributors, under the MIT License (`assets/Flacora-LICENSE.txt`).
- The glass is drawn by [liquid-rust](https://crates.io/crates/liquid-rust), by al1h3n, under
  the MIT License (`assets/liquid-rust-LICENSE.txt`).
- Album information and covers found online come from [MusicBrainz](https://musicbrainz.org)
  and the [Cover Art Archive](https://coverartarchive.org). MusicBrainz's data is published
  under open licences; cover images belong to their owners.

The licences are built into the program: `rustmusic --licences` prints them, and **Licences**
in Settings shows them.
