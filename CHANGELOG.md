# Changelog

All notable changes to RustMusic are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html); the README says what the
numbers cover.

## [0.1.2] - 2026-12-24

### Added

- Flacora: five more extensions built in, Ares, Artemis, Demeter, Hades and Triton. There are now 27.
- Flacora: a download looks after itself, as in Flacora 1.0.9. When an extension fails, the next one
  that takes the same link is tried. When the network is gone or a site asks to wait, the download
  waits and goes on. An extension that says nothing for 15 minutes is stopped.
- Flacora: when no extension gets through, the queue says that a VPN may be why.
- Flacora: file names with the track number, and folders by track artist and album.

### Changed

- The first scan of a music folder reads several files at once: 10,000 new songs in 5.2 seconds
  instead of 47 on the test PC. All of them show and play after 0.3 seconds, by file name; their
  albums follow after about a second, and the rest as it is read.
- Music is decoded a second ahead: playing CD-quality music takes about half the processor time,
  a slow disk is not heard, and a sound device that is unplugged is replaced by the one there is.
- Checking 10,000 songs at the next start takes 0.07 seconds, and a search of them 0.0002.
- The library takes a third less memory: each artist, album and genre name is held once.
- The sound device is let go when nothing has played for 10 seconds, so that a paused player uses
  next to no processor time. While another program is in front, the window is drawn less often.
- Flacora's extensions are installed several at once, and only the part made for your system.
- While music plays, only the position is saved every few seconds, not the whole queue.
- Flacora: a track that is already in the queue is not queued a second time, and long playlists are
  listed up to 10,000 tracks instead of 1,000.
- Flacora: an extension whose program was damaged on the way is refused.
- An update of RustMusic now updates Flacora's extensions as well: newer versions replace the
  installed ones and new extensions are added. One you removed stays removed, and one you updated
  yourself is never replaced by an older version.
- The built-in extensions are the latest ones. Seven have a new name, and keep your choices:
  FlacDownloader is now Apollo, Rhythmax is Nereus, Cyan is Hermes, Lucida is Athena, DoubleDouble
  is Zeus, Monochrome is Poseidon and Zarz is Hera.

### Fixed

- Flacora: a one-click download takes the best quality there is of each track, then the next best,
  instead of stopping with "Hi-Res is not available for this track". Trying a download again uses
  the extension's options as they are now.
- Flacora: "CloakBrowser could not start … ProcessSingleton for your profile directory". A download
  or a check that needs the browser now counts as finished only once the browser is really closed,
  and two windows of RustMusic take turns with it.

## [0.1.0] - 2026-12-24

The first version of RustMusic: a desktop music player for the music files you already have, for
Windows, macOS and Linux.

The project started again at this number. **Players numbered 3.x to 6.x do not update themselves
to 0.1.0**, because they take it for an older version: download it once by hand (see the README),
and it updates itself from then on. The settings, the queue, the covers and Flacora's data are
kept.

### Added

- **The library.** RustMusic reads a music folder with everything inside it, shows its albums,
  artists and tracks, and follows the files as they change. Home shows what was added last, and
  search finds any part of a title or a name.
- **Playback** of MP3, FLAC, WAV, AIFF, Ogg Vorbis, AAC and ALAC, with a queue that can be
  reordered, shuffle and repeat. The queue and the place in the track are remembered.
- **Covers** from the music files, from images in their folders and, unless it is switched off,
  from the Cover Art Archive.
- **Flacora**, a lossless download center, with its 22 extensions built in.
- **Updates.** RustMusic finds, checks and installs its new versions from GitHub.
- **The system's media controls** and media keys on Windows, macOS and Linux, and Discord Rich
  Presence.
- **A window of its own.** Its own title bar, with tabs that each keep their page, and panes of
  liquid glass over the page that take on the colour of the music, in a dark and a light theme.
  "Reduce transparency" in the settings paints solid panes instead.
- **Play history.** Home shows the albums played last and the tracks played most. The counts
  stay on the computer and can be cleared in the settings.
- **Small.** About 20 MB for a library of 10,000 tracks, besides what the graphics driver takes,
  and about one picture a second while music plays.
- **The server.** `rustmusic --server` serves a folder's tracks, albums, artists, covers and
  audio over a small local HTTP API.

[0.1.2]: https://github.com/LilVoxa/RustMusic/releases/tag/0.1.2
[0.1.0]: https://github.com/LilVoxa/RustMusic/releases/tag/0.1.0
