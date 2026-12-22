# PORTING.md — webtorrent-cli → trrnt

Parity contract and acceptable/unacceptable differences live in [PARITY.md](./PARITY.md).
This file is the reviewer's map from the JS source to the Rust implementation.

## Item correspondence

| `webtorrent-cli` source (`bin/cmd.js` unless noted) | Rust item |
| --- | --- |
| `options` groups, `commands`, yargs aliases/strictness | `src/cli.rs` — `build_command`, `Cli`, `CommandKind`, `SelectChoice` |
| `init(argv)` (quiet, omx display, subtitles flags, pip, not-on-top, limits conversion, on-done/on-exit split, player args) | `cli.rs::cli_from_matches`, `player::build_player_args`, `commands::effective_quiet`, `session::create_session` |
| `runInfo` + `parse-torrent` + `magnet-uri` | `commands::run_info`, `torrent::{info_json_for_identifier, parse_torrent_bytes, parsed_torrent_to_json, magnet_to_json}` |
| `runCreate` + `create-torrent` (`index.js`, `get-files.js`, `piece-length`) + `junk` | `commands::run_create`, `create::{create_torrent, choose_piece_length, is_junk, collect_dir_files}` |
| `runDownload`, `onReady`, `onSelection`, `openPlayer`, `playerExit`, done handler | `commands::{run_download, add_download_torrent, spawn_local_player, spawn_completion_watcher, spawn_stdout_stream, spawn_casts}` |
| `runDownloadMeta` | `commands::run_download_meta` |
| `runSeed` (+ delegation for `.torrent`/magnet) | `commands::run_seed` |
| `drawTorrent`, `getRuntime` | `src/ui.rs` — `draw_once`, `spawn_ui`, `format_runtime`, `format_estimate` |
| `webtorrent/lib/server.js` (stream routes, ranges, headers, HTML pages) | `src/server.rs` — `serve_index`, `serve_torrent`, `serve_file`, `parse_range`, `start_stream_server`, `start_subtitles_server` |
| `playerArgs` tables, `vlc-command` | `src/player.rs` — `build_player_args`, `find_executable`, `find_vlc`, `spawn_player`, `launch_iina` |
| `airplay-js`, `chromecasts`, `nodebmc`, `dlnacasts` blocks | `src/cast.rs` — `cast_airplay`, `cast_chromecast`, `cast_xbmc`, `cast_dlna` |
| `processInputs`, invalidArguments list | `commands::validate_multi_inputs`, `cli::invalid_multi_input_arguments` |
| `gracefulExit`, `fatalError`, `errorAndExit` | `commands::{graceful_exit, wait_for_exit}`, `main::main` error printing |
| `on-done` / `on-exit` `cp.spawn(..., {shell:true}).unref()` | `util::spawn_shell_parts` |
| `prettier-bytes` | `util::prettier_bytes` / `prettier_bytes_u64` |
| `moment.duration().humanize()` | `util::humanize_seconds` |
| `range-parser` (single first range, invalid → 200) | `server::parse_range` |
| `encodeRFC5987` | `util::encode_rfc5987` |
| `network-address` | `util::network_address` (first non-loopback IPv4, else IPv6) |
| `mime` | `mime_guess` |
| `ecstatic` (subtitles server) | `server::start_subtitles_server` |
| `parse-torrent` JSON date (`new Date(secs*1000).toISOString()`) | `util::iso8601_utc_from_unix_secs` (extended ±6-digit years) |
| `parse-torrent` file path join (`path.join(...).slice(1)`) | `torrent::parse_torrent_bytes` using `std::path::MAIN_SEPARATOR_STR` |
| `bencode` npm (sorted keys, Buffer values, number coercion) | `src/bencode.rs` — `Value`, `decode`, `encode` (BTreeMap sorted byte keys) |
| WebTorrent `Client` / `Torrent` / chunk store / DHT / trackers / server | `src/session.rs` + `librqbit` (`Session`, `AddTorrentOptions`) |
| `process.on('exit' ...)` unexpected-error banner | not ported (errors print `Error: …` and exit 1) — see divergences |

## Test correspondence

| JavaScript test (`test/basic.js`) | Rust test |
| --- | --- |
| `webtorrent help` (`help`, `--help`, bare) | `tests/cli.rs::help_surfaces_exit_zero_and_show_usage` |
| `webtorrent version` (`version`, `--version`, `-v`) | `tests/cli.rs::version_surfaces_print_package_version` |
| `info /path/to/file.torrent` (+ bad path) | `tests/cli.rs::info_matches_recorded_parse_torrent_corpus`, `info_errors_and_out_file` |
| `info magnet_uri` | `tests/cli.rs::info_magnet_and_hex_match_recorded_goldens` |
| `create /path/to/file` (info hash check) | `tests/cli.rs::create_single_file_matches_create_torrent_golden`, `create_directory_matches_create_torrent_golden` |
| `download <torrent file> (with local content)` / done message `successfully` | `tests/local_net.rs::seed_and_download_roundtrip_with_scripts` (real seed→download; `--quiet` run; success line covered by unit/UI code and non-quiet output paths), plus local tracker flows below |
| (disabled) `downloadmeta <torrent-id>` | `tests/local_net.rs::downloadmeta_saves_a_torrent_file_from_a_magnet` |

Additional coverage not in the JS suite:
`tests/local_net.rs` (selection list/index/error, stdout stream, HTTP server full/ranges/
HEAD/OPTIONS/404, multi-input, blocklist, on-done/on-exit), `tests/linux_iso.rs` (opt-in
real Debian ISO download + SHA-256), unit tests inside every `src/` module, and the
recorded corpus in `tests/fixtures/` (see `tests/fixtures/NOTICE.md`).

## Intended divergences (behavior changes, all in PARITY.md)

- No WebRTC peer transport / no BEP 19 web seeds (librqbit); DHT, trackers, LSD, TCP/uTP
  are supported.
- `--verbose` shows aggregate peer counts instead of the per-wire table.
- Casting implementations are best-effort and not hardware-tested; Chromecast subtitles
  forwarding is not sent.
- Fixed JS bugs: `downloadmeta --quiet` saves; `downloadmeta --stdout` writes bytes;
  `--stdout` exits silently after the stream; `--interactive-select` picks the single file.
- `created by` = `trrnt`; `version` = Rust package + librqbit version.
- Engine preallocates files while paused/listing; completed contents match.
- Multi-input `seed` with a mixed `.torrent`/magnet and content paths is not delegated
  per-input like the JS loop; a single torrent identifier delegates to `download` as in
  the original.
- `--port` fallback is done for any bind failure (the JS CLI only retries EADDRINUSE /
  EACCES).

## Quirks kept intact

- Multi-input rejection message and argument order: `airplay, chromecast, dlna, mplayer,
  mpv, omx, vlc, iina, xbmc, stdout, select, subtitles, smplayer`.
- `--select` with a non-numeric value lists files; `--select`/`-s` without a value lists.
- Default file index rule: `reduce((a,b) => a.length > b.length ? a : b)` — equal-length
  ties pick the later file; list indexes stay in torrent order.
- Listing text and re-run hint (`To select a specific file, re-run ... --select [index]`).
- `--omx` missing value → `hdmi`; `--omx` display appended after `-o`; `--chromecast`
  missing value → all devices; `--player-args` split on single spaces.
- Player argument tables verbatim (VLC, IINA, MPV, MPlayer, SMPlayer, OMX, subtitles,
  not-on-top, pip).
- Create default tracker tier list (8 WebTorrent trackers) and `encoding: UTF-8`;
  top-level `announce` = first tier; announce replaces defaults when `--announce` given.
- `piece-length` formula including `max(16384, ...)` and 16 KiB floor; `junk` package list
  (`Thumbs.db`, `Desktop.ini`, `~$` backups, `@eaDir`, `._*`, `__MACOSX`, etc.); hidden
  entries skipped during directory walk; zero-length file entries included.
- Magnet decoder quirks: split `&`, skip params whose `=` split is not exactly two;
  `dn` decodes then replaces `+` with space; `tr/xs/as/ws/kt/so` percent-decoded; repeated
  keys become arrays; `ix` numeric; `so` BEP 53 expand; `infoHash` lowercased; convenience
  `announce`/`urlList`/`peerAddresses` deduplicated preserving order; JSON emitted with
  parse-torrent's deletion of `infoHashBuffer`.
- JSON pretty output: 2-space indent, preserved insertion order, **no trailing newline**.
- `info` deletes `info`, `infoBuffer`, `infoHashBuffer`; `urlList` supports `url-list` as a
  single string or list; `announce-list` flattened before `announce`; duplicate announce
  URLs dropped preserving order.
- HTTP server path layout `/webtorrent/<infoHash>/<file path>`, range fallback to 200 on
  invalid/unsatisfiable ranges, first range of a multi-range header, DLNA headers, RFC 5987
  `Content-Disposition`, `OPTIONS` 204 echoing `Access-Control-Request-Headers`.
- `--on-done` and `--on-exit` spawn detached shell commands; `gracefulExit` prints
  `trrnt is exiting...`, runs `--on-exit`, pauses the session; errors print to **stdout**
  with an `Error:` prefix and exit 1.
- `downloadmeta` writes `<out>/<infoHash>.torrent` (default current directory).
- `--airplay` etc. only change the streaming host to the LAN address and suppress the
  "Downloading to" line (temp folder default when streaming).

## Follow-ups

- WebRTC peer wire and BEP 19 web seeds if strict WebTorrent swarms are required
  (librqbit lacks both).
- Per-wire verbose table once the engine exposes per-peer snapshots (currently Python/JS
  parity stops at aggregate counters).
- Validate Chromecast/DLNA/Kodi/AirPlay against physical hardware; add Chromecast subtitle
  tracks if `rust_cast` grows media-track support.
- Automated PTY test for `--interactive-select`.
- Player-launch integration test with a fake player executable on each OS.
- `--dht-port` and rate-limit enforcement are unit-tested at the conversion layer; add
  throttled-transfer integration coverage when needed.
- Multi-input mixed `seed` delegation (see divergences).

## Verification

Commands run in `trrnt/` on Windows (Rust 1.100.1, PowerShell 7):

| Command | Result |
| --- | --- |
| `cargo build --all-targets` | success |
| `cargo test --all-targets` | **51** unit + **14** CLI parity + **2** ISO helper (+1 ignored) + **6** local-network = **73 passed, 0 failed, 1 ignored** |
| `cargo clippy --all-targets` | **clean** (exit 0, zero warnings) |
| `cargo fmt --check` | clean (exit 0) |
| `cargo test --test linux_iso -- --ignored --nocapture` | **passed** — Debian 13.8.0 amd64 netinst ISO, 794,820,608 bytes, SHA-256 `3770c7a54890f7574a68a8b402e553806a81d6bccfb379554caad3a9a857931e` matched Debian's `SHA256SUMS`; 54.88 s end-to-end |
| `node` live differential | not run: the `webtorrent-cli` wrapper crashes on this host's Node v23 (native addon access violation `0xC0000005`); the corpus was recorded with its underlying libraries (`parse-torrent@9.1.3`, `create-torrent@6.0.17`) instead |

Size note: `src/` is **4,700 non-test lines** plus ~730 inline unit-test lines and ~1,190
integration-test lines, vs ~915 JS source lines. The JS file is a thin wrapper delegating
to external npm packages (`webtorrent`, `parse-torrent`, `create-torrent`, `magnet-uri`,
`ecstatic`, player/cast libraries); the Rust port includes in-tree equivalents for
bencode, parse-torrent JSON + magnet decoding, create-torrent, the streaming HTTP server,
range/CORS/DLNA handling, casting clients, and CLI parsing, plus doc comments and explicit
error propagation — that accounts for the ~5× rather than the JS/TS 2–3× norm.
