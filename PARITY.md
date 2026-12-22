# Parity contract — `trrnt`

## End state

**A — replacement.** A standalone Rust binary (`trrnt`), no binding layer, no Ex-Node
runtime. The JavaScript `webtorrent-cli` source in `../webtorrent-cli/` is the reference
implementation only; it is not imported or shipped.

## Unit of parity

One process invocation: **argv in → stdout + stderr + exit code out**, plus the artifacts
it produces (`.torrent` bytes, downloaded file bytes, and responses from the embedded HTTP
server). For network behavior, parity is judged on observable results (file bytes, stored
metadata, JSON output) rather than wire timing.

## Acceptable differences

- Log/UI wording, color, ordering of redraw frames, and clear-screen escape codes; the
  phrase `torrent downloaded successfully` and the `Error:` prefix are kept.
- `version` text identifies this Rust binary/engine: `0.1.0 (librqbit 9.1.0)`.
- `created by` in torrents produced by `create`/`seed` defaults to `trrnt` instead of
  `WebTorrent <https://webtorrent.io>`.
- `creation date` is current wall-clock time (the JS original also uses `Date.now()`).
- Directory file traversal order is sorted by OS filename; the original uses OS
  `fs.readdir` order. Single-file torrents are byte-for-byte infohash-equivalent; the
  recorded directory fixtures also match on the test host.
- Engine layout behavior: the Rust engine preallocates files at final length (sparse/zero
  filled) while paused (e.g. `--select` listing); the JS engine creates files as data
  arrives. Completed file contents are identical.
- Peer transports: TCP/uTP, DHT, HTTP/UDP trackers, LSD. No WebRTC peer transport and no
  BEP 19 web seeds (engine capability; documented in `PORTING.md`).
- Per-wire verbose table is replaced by aggregate counts (`Queued peers`, `Blocked peers`,
  `Peers live/live`) because the engine exposes aggregate counters.
- Casting is best-effort (mDNS + Cast v2 / DLNA SSDP+SOAP / Kodi JSON-RPC / AirPlay legacy
  `/play`); Chromecast subtitle forwarding is not implemented.
- Interactive picker uses `inquire` (blocking terminal UI) instead of `inquirer`; the
  non-TTY message is kept verbatim. Path sort is case-insensitive rather than
  locale-dependent `localeCompare`.
- HTML index/torrent pages use `trrnt` branding and stay on the same `/webtorrent/...`
  route layout.
- Temp directory names (`trrnt-*`).

## Unacceptable differences

- Exit codes: `0` for success, `1` for expected/fatal errors and CLI usage errors.
- `info` JSON: structure, field names, insertion order, values (ISO dates including
  extended years, pieces hex, file paths with platform separators, deduplicated announce /
  url-list), and the deletion of `info`, `infoBuffer`, `infoHashBuffer`.
- `create`: `infoHash`, piece hashes and piece length, file list/offsets/lengths, announce
  tiers (default tracker list unless `--announce`), and exclusion of hidden/junk files.
- Downloaded bytes: exact file content (verified over a local tracker and against Debian's
  published SHA-256 for a real 794 MB ISO).
- Torrent identifier handling: magnet parsing (repeated keys, `dn` plus-decoding,
  `tr/xs/as/ws` decoding, `kt`, `ix`, `so`, base32 info hashes, dedup), hex/base32 info
  hashes, and HTTP/local `.torrent` identifiers.
- Option names/aliases/defaults and rejection of unknown flags; multi-input validation
  order and message text.
- Embedded server: bytes served, `Range`/`HEAD`/`OPTIONS`/CORS/DLNA headers, 206
  `Content-Range`, full-200 fallback on unsatisfiable ranges, 404/405 pages.
- `--select` semantics (listing, index selection, invalid-index message), `--stdout`
  content, `--on-done`/`--on-exit` executions, `downloadmeta` saved `<infoHash>.torrent`.

## Dated decisions (source bugs fixed, not reproduced)

1. `downloadmeta --quiet` in JS returns from the `infoHash` handler before attaching the
   metadata/save handler, so it hangs and never writes the file. **trrnt** saves silently.
2. `downloadmeta --stdout` in JS leaves `argv.out` undefined and builds an
   `undefined/<hash>.torrent` path. **trrnt** writes the `.torrent` bytes to stdout.
3. `--stdout` in JS keeps the process alive after piping (or would print an exit banner into
   the binary stream). **trrnt** shuts down silently once the stream is fully copied.
4. `--interactive-select` on a one-file torrent in JS deselects every file and skips the
   prompt, then never re-selects. **trrnt** selects the only file.
5. `created by` default and `--version` identity (branding, see above).
6. `create` piece-length for totals above ~1 TiB: JS 32-bit shift wraps/clamps; **trrnt**
   clamps to a 1 GiB shift maximum instead of reproducing the wrap.

## Measurement

- **Corpus:** 8 real `.torrent` files (`leaves`, `alice`, `folder`, `numbers`,
  `lots-of-numbers`, `bunny`, `sintel`, `leaves-metadata`) with their `info` JSON recorded
  from `parse-torrent@9.1.3`/`magnet-uri@6.0.0`; a magnet URI and a bare hex hash; two
  `create` outputs recorded from `create-torrent@6.0.17` (single file `sample.bin` 50,000
  bytes and a four-file directory with a zero-length file, hidden file and `Thumbs.db`).
- **Harness:** `tests/cli.rs` replays the corpus through the built binary and compares
  JSON structurally (path separators normalized `/` in paths). `tests/local_net.rs` runs
  live two-process seed/download flows with a local HTTP tracker (6 tests). Unit tests
  cover bencode, metadata, magnet, create, UI formatting, options, server parsing, casting
  XML, limits, and fallback ports.
- **Denominator (recorded corpus):** 8 info-file cases, 1 magnet case, 1 hex case,
  2 create cases = **12/12 matched** the recorded JS outputs (with the three documented
  branding/timestamp fields excluded), plus **0** differences in CLI/format tests. Real
  network E2E: 1 real Linux ISO (`debian-13.8.0-amd64-netinst.iso`, 794,820,608 bytes)
  SHA-256 verified (`3770c7a5…7931e`).
- **Live differential note:** the Node CLI wrapper itself crashes on this host's Node
  v23 with a native addon access violation (exit `0xC0000005`), so the corpus was recorded
  directly through the exact libraries the CLI calls (`parse-torrent`, `create-torrent`),
  applying the CLI's formatting (`JSON.stringify(..., undefined, 2)` plus field deletion).

Run the harness with `cargo test --all-targets`; the Linux ISO check is opt-in via
`cargo test --test linux_iso -- --ignored --nocapture` (see `PORTING.md` for results).
