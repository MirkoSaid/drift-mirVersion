# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Thirty-three audio visualizers from Cliamp (`Ctrl-V` toggles, `V` rotates):
  Bars, BarsDot, ClassicPeak, Columns, Wave, Scope, Retro, Mirror, Pulse,
  Stereo, Rain, Bricks, Scatter, Matrix, Binary, Sakura, Bubbles, Firework,
  Heartbeat, ClassicLED, BarsOutline, Flame, Logo, Terrain, Butterfly, Ascii,
  Firefly, Mosaic, Sand, Geyser, RedSector, YinYang and Ethereal. They occupy
  the lower half of the right-hand list in every view except the playlist
  browser. Audio is tapped from the default sink monitor with `parec`, with a
  synthetic fallback when PulseAudio/PipeWire tools are unavailable. The
  spectrum colours are named ANSI colours, so the terminal (and therefore the
  Omarchy theme) paints them.
- World radio browser on `Shift+R`: browse internet stations by country or
  genre, search by name, sort by votes/listens/trend/name, and play live
  HTTP(S) streams directly in mpv. Stations can be queued, saved in playlists
  and appear in history; downloads remain for YouTube tracks only.
- The queue panel on the left lists "Up next", with the current song's cover
  art in its own block below it, top-aligned with the right column's
  list/visualizer divider; the "♪ Drift" brand is centred above the column.

### Changed

- The decorative bottom equalizer strip was removed; the pause glyph stays in
  its original place on the Now Playing title row.
- The song list stays on the right, with its section tabs directly above it,
  and the queue box now sits on the left on every list view. Drift still opens
  on the Queue tab by default; lyrics and cover keep their existing
  full-screen layouts.

## [1.7.0] - 2026-11-15

### Added

- Tabbed help menu with six pages (Start, Navigate, Playback, Library, Menus,
  Commands). Switch pages with `←`/`→`, `h`/`l`, `Tab` or `1`-`6`; `j`/`k` still scroll. (#19)
- MPRIS documentation and setup guide. (#22)
- Config options are now documented in the README.

### Changed

- Tracks start playing much faster. Resolving a song used to take around 4-6s. (#20)
  - Streams are resolved with yt-dlp's `visionos` client, which is faster at the same quality.
  - Resolved URLs are cached for 4 hours.
  - The next queued track is resolved while the current one plays.
  - `mpv` is spawned as soon as a track is requested, not after resolving finishes.
- Updated dependencies: ratatui 0.30.2 (#23), dirs 7.0.0, souvlaki 0.9.3.
