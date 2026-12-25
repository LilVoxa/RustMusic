# Changelog

All notable changes to RustMusic are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html); the README says what the
numbers cover.

## [0.1.0] - 2026-12-25

The first version of RustMusic: a desktop music player for the music files you already have, for
Windows, macOS and Linux.

The project started again at this number. **Players numbered 3.x to 6.x do not update themselves
to 0.1.0**, because they take it for an older version: download it once by hand (see the README),
and it updates itself from then on. The settings, the queue, the covers and Flacora's data are
kept. The same goes for the first 0.1.0 of 24 December, which this one replaces.

### Added

- **The library.** RustMusic reads a music folder with everything inside it, shows its albums,
  artists and tracks, and follows the files as they change. Home shows what was added last, and
  search finds any part of a title or a name.
- **Playback** of MP3, FLAC, WAV, AIFF, Ogg Vorbis, AAC and ALAC, with a queue that can be
  reordered, shuffle and repeat. The queue and the place in the track are remembered.
- **Covers** from the music files, from images in their folders and, unless it is switched off,
  from the Cover Art Archive.
- **Flacora**, a lossless download center, with its 27 extensions built in. A download takes the
  best quality there is of each track, then the next best. When an extension fails, the next one
  that takes the same link is tried; when the network is gone or a site asks to wait, the download
  waits and goes on. When nothing gets through, the queue says that a VPN may be why.
- **Updates.** RustMusic finds, checks and installs its new versions from GitHub, and Flacora's
  extensions with them: newer ones replace the installed ones and new ones are added. An extension
  you removed stays removed. Those with a new name keep your choices.
- **The system's media controls** and media keys on Windows, macOS and Linux, and Discord Rich
  Presence.
- **A window of its own.** Its own title bar, with tabs that each keep their page, and panes of
  liquid glass over the page that take on the colour of the music, in a dark and a light theme.
  "Reduce transparency" in the settings paints solid panes instead.
- **Play history.** Home shows the albums played last and the tracks played most. The counts
  stay on the computer and can be cleared in the settings.
- **Fast.** On the test PC, 10,000 new songs show and play after 0.3 seconds and are read in 5.2.
  Checking them at the next start takes 0.07 seconds, a search of them 0.0002, and they take 8 MB of
  memory. Playing CD-quality music takes about 0.4% of one processor core, and a paused player next
  to nothing.
- **The server.** `rustmusic --server` serves a folder's tracks, albums, artists, covers and
  audio over a small local HTTP API.

[0.1.0]: https://github.com/LilVoxa/RustMusic/releases/tag/0.1.0
