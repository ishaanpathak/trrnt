# trrnt

A fast, cross-platform BitTorrent command-line client — a Rust rewrite of
[`webtorrent-cli`](https://github.com/webtorrent/webtorrent-cli). One static binary, no Node
runtime, same command surface.

```
trrnt [command] <torrent-id> [options]
```

The torrent engine is [`librqbit`](https://github.com/ikatson/rqbit): TCP/uTP peer
connections, DHT, HTTP/UDP trackers, local service discovery, streaming, seeding, and
torrent creation, with a native streaming HTTP server embedded in the CLI.

## Build and run

```bash
cargo build --release
./target/release/trrnt --help
```

Requires Rust 1.85+ (edition 2024). Builds on Linux, macOS, and Windows.

Release builds are tuned for distribution: thin LTO, a single codegen unit, symbol
stripping, and abort-on-panic.

## Commands

| Command | What it does |
| --- | --- |
| `trrnt [download] [torrent-id]...` | Download one or more torrents (the default command) |
| `trrnt downloadmeta <torrent-id>...` | Fetch metadata only and save `<infoHash>.torrent` |
| `trrnt seed <inputs>...` | Create a torrent from a file/folder and seed the existing data |
| `trrnt create <input>` | Write a `.torrent` file (stdout or `--out`) |
| `trrnt info <torrent-id>` | Print parsed torrent information as JSON |
| `trrnt version` | Print version information |
| `trrnt help` | Show help |

A `<torrent-id>` is a magnet URI, an HTTP(S) URL to a `.torrent` file, a filesystem path to
a `.torrent` file, or an info hash (40-char hex or 32-char base32).

## Examples

```bash
# Download to the current directory
trrnt download "magnet:?xt=urn:btih:..."

# Download a .torrent from URL into a chosen folder
trrnt "https://example.org/linux.iso.torrent" --out ./iso

# Stream to a local player (streaming mode uses a temp folder and serves HTTP)
trrnt "magnet:..." --vlc
trrnt "magnet:..." --mpv --player-args="--really-quiet"

# Stream one file to stdout
trrnt "magnet:..." --select 1 --stdout > file.bin

# Seed a folder and print its magnet URI
trrnt seed ./my-folder --quiet

# Show torrent info, create a torrent, fetch metadata
trrnt info ./file.torrent
trrnt create ./my-folder --out my-folder.torrent -a udp://tracker.example:6969/announce
trrnt downloadmeta "magnet:?xt=urn:btih:..." --out ./meta

# Cast (best-effort; see Casting below)
trrnt "magnet:..." --chromecast
trrnt "magnet:..." --dlna
```

Run `trrnt --help` for the full option table (it mirrors `webtorrent-cli`'s options:
`--out`, `--select`, `--interactive-select`, `--subtitles`, `--port`, `--blocklist`,
`--announce`, `--quiet`, `--download-limit`, `--upload-limit`, `--pip`, `--verbose`,
`--playlist`, `--player-args`, `--torrent-port`, `--dht-port`, `--not-on-top`,
`--keep-seeding`, `--no-quit`, `--on-done`, `--on-exit`, and the streaming flags).

## Behavior

- **Default output**: downloading writes to the current directory (`--out` overrides);
  streaming to a player/cast device/stdout uses a temporary folder, and the embedded HTTP
  server serves the torrent at `http://localhost:<port>/webtorrent/<infoHash>/<path>` with
  `Range`, `HEAD`, `OPTIONS`, CORS, and DLNA headers. If the requested port is busy a free
  port is selected automatically.
- **Selection**: `--select` lists the files and exits; `--select <index>` downloads only
  that file; `--interactive-select` opens a terminal picker; default is all files, with the
  largest file used for streaming/player URLs.
- **Limits and blocking**: `--download-limit` / `--upload-limit` are kB/s; `--blocklist`
  accepts a local file (PeerGuardian-style `name:start-end` ranges) or URL.
- **Scripts**: `--on-done` / `--on-exit` are split on spaces and run through the system
  shell, like the original.
- **Ports**: `--torrent-port` and `--dht-port` pin the peer/DHT ports; `--port` pins the
  streaming HTTP server.
- **UI**: an interactive full-screen status view (built with `ratatui`) shows the torrent
  name, a progress bar with percentage, download/upload speed, peers, ETA, elapsed time,
  and the server/destination, redrawn on a 100 ms cadence. It is suppressed by `--quiet`,
  `--stdout`, or a piped stdout (plain output in those cases). On completion it prints
  `torrent downloaded successfully from N/N peers in Ns!` and exits unless `--keep-seeding`,
  a player/stream target is active, or a client connected to the HTTP server. Output is
  ANSI-colored and honors `NO_COLOR` / `CLICOLOR` / `CLICOLOR_FORCE`; piped output is plain.

### Casting (best-effort)

- `--chromecast [name...]` discovers `_googlecast._tcp` devices and loads the stream through
  the Cast v2 channel (Default Media Receiver). Bare `--chromecast` targets all devices;
  names filter devices case-insensitively.
- `--dlna` discovers MediaRenderers via SSDP and sends `SetAVTransportURI` + `Play` over
  SOAP.
- `--xbmc` finds Kodi JSON-RPC HTTP servers via mDNS and calls `Player.Open`.
- `--airplay` finds `_airplay._tcp` receivers and POSTs AirPlay's legacy `/play` endpoint.
- `--subtitles` is served from a small CORS-enabled HTTP file server for DLNA (and is
  passed to local players); Chromecast subtitle forwarding is not implemented.

Casting paths are implemented without physical cast hardware to verify against; treat them
as experimental. Local players (`--vlc`, `--mpv`, `--mplayer`, `--smplayer`, `--omx`,
`--iina`) are spawned as processes with the original CLI's argument sets.

## Differences from webtorrent-cli

See [`PARITY.md`](PARITY.md) for the parity contract and [`PORTING.md`](PORTING.md) for the
full item-by-item notes. Highlights:

- `created by` in newly created torrents defaults to `trrnt`; `version` prints
  `0.1.0 (librqbit 9.1.0)`.
- Peer transport is TCP/uTP (not WebRTC), and BEP 19 web seeds are not supported by the
  engine. DHT, HTTP/UDP trackers, and local discovery are supported.
- The progress UI shows aggregate peer counts rather than a per-connection wire table.
- Three JS bugs are fixed rather than reproduced: `downloadmeta` saves with `--quiet` and
  writes bytes with `--stdout`; `--stdout` exits cleanly after the stream finishes; and
  `--interactive-select` selects the only file of a single-file torrent.

## Testing

```bash
cargo test --all-targets      # 52 unit, 15 CLI, 2 ISO helpers, 6 local-network tests
cargo clippy --all-targets    # clean at the configured lint level
cargo fmt --check
```

- `tests/cli.rs` — recorded golden corpus generated with the original JS libraries
  (`parse-torrent@9.1.3`, `create-torrent@6.0.17`) covering `info` on eight real torrent
  fixtures, magnet/hex identifiers, `create` info-hash/piece parity for files and folders,
  help/version, option parsing, and error paths.
- `tests/local_net.rs` — real two-process seed → download tests over a local HTTP tracker:
  round-trip with `--on-done`/`--on-exit` scripts, `--blocklist`, selection/list modes,
  `--stdout`, `downloadmeta` from a magnet, multi-input runs, and the embedded HTTP
  server (`GET`/`HEAD`/`OPTIONS`/ranges/404).
- `tests/linux_iso.rs` — opt-in end-to-end test that downloads the current Debian amd64
  netinst ISO from the public BitTorrent network and verifies Debian's published SHA-256:

  ```bash
  cargo test --test linux_iso -- --ignored --nocapture
  ```

  Verified in development: `debian-13.8.0-amd64-netinst.iso`, 794,820,608 bytes,
  SHA-256 `3770c7a54890f7574a68a8b402e553806a81d6bccfb379554caad3a9a857931e`
  matched in ~55 seconds.

## License

MIT. Behavior-compatible rewrite of `webtorrent-cli` (MIT, Feross Aboukhadijeh / WebTorrent
LLC). Test fixture provenance is recorded in `tests/fixtures/NOTICE.md`.
