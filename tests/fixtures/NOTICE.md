# Test fixtures provenance

- `torrents/` — `.torrent` fixtures (leaves, alice, folder, numbers, lots-of-numbers,
  bunny, sintel, corrupt, leaves-metadata) and `blocklist.txt` copied from
  `webtorrent-fixtures@2.0.3` (MIT, WebTorrent LLC; fixture content is public domain or
  Creative Commons).
- `golden/info_file_*.json`, `golden/info_leaves_magnet.json`,
  `golden/info_direct_hex.json` — recorded from `parse-torrent@9.1.3` /
  `magnet-uri@6.0.0` output formatted exactly like `webtorrent-cli info` (JSON.stringify 2
  spaces; `info`/`infoBuffer`/`infoHashBuffer` removed). Paths in these files use `\`
  (recorded on Windows); tests normalize path separators.
- `golden/create_sample_file.json`, `golden/create_sample_dir.json` — recorded from
  `create-torrent@6.0.17` (default tracker list, `createdBy` WebTorrent) for `sample.bin`
  and `sample-dir/`.
- `sample.bin`, `sample-dir/`, `select-dir/` — generated for this repository (deterministic
  byte patterns / small text files), including a hidden file and `Thumbs.db` to cover the
  junk filter and zero-length files.
