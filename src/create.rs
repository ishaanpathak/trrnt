use std::fs;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use sha1::{Digest, Sha1};

use crate::bencode::{self, Value};
use crate::util::{hex_encode, unix_secs_ceil_now};

/// The default tracker tiers create-torrent embeds when no `--announce` is given.
pub(crate) const DEFAULT_TRACKERS: [&str; 8] = [
    "udp://tracker.leechers-paradise.org:6969",
    "udp://tracker.coppersurfer.tk:6969",
    "udp://tracker.opentrackr.org:1337",
    "udp://explodie.org:6969",
    "udp://tracker.empire-js.us:1337",
    "wss://tracker.btorrent.xyz",
    "wss://tracker.openwebtorrent.com",
    "wss://tracker.webtorrent.dev",
];

/// `created by` default. Branding divergence from webtorrent-cli's
/// "WebTorrent <https://webtorrent.io>" (recorded in PARITY.md).
pub(crate) const DEFAULT_CREATED_BY: &str = "trrnt";

#[derive(Debug, Clone)]
pub(crate) struct CreateOptions<'a> {
    pub(crate) announce: Option<&'a str>,
    pub(crate) created_by: &'a str,
    pub(crate) creation_date: i64,
}

impl Default for CreateOptions<'_> {
    fn default() -> Self {
        Self {
            announce: None,
            created_by: DEFAULT_CREATED_BY,
            creation_date: unix_secs_ceil_now(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreatedTorrent {
    pub(crate) bytes: Vec<u8>,
    pub(crate) info_hash: String,
    pub(crate) name: String,
    pub(crate) trackers: Vec<String>,
}

struct SourceFile {
    fs_path: PathBuf,
    components: Vec<String>,
    length: u64,
}

fn is_junk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name == "npm-debug.log"
        || (name.starts_with('.') && name.ends_with(".swp"))
        || matches!(
            name,
            ".DS_Store"
                | ".AppleDouble"
                | ".LSOverride"
                | "Icon\r"
                | "__MACOSX"
                | "Thumbs.db"
                | "ehthumbs.db"
                | "Desktop.ini"
        )
        || name.starts_with("._")
        || name == ".Spotlight-V100"
        || name.contains(".Trashes")
        || name.ends_with('~')
        || name.ends_with("@eaDir")
        || lower == "icon\r"
}

fn collect_dir_files(root: &Path, current: &Path, out: &mut Vec<SourceFile>) -> Result<()> {
    let mut entries = fs::read_dir(current)
        .with_context(|| format!("error reading directory {}", current.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("error reading directory {}", current.display()))?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || is_junk(&name) {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.is_dir() {
            collect_dir_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .with_context(|| format!("error stripping root {}", root.display()))?;
            let components = relative
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            out.push(SourceFile {
                fs_path: path,
                components,
                length: metadata.len(),
            });
        }
    }
    Ok(())
}

/// The `piece-length` npm formula:
/// `Math.max(16384, 1 << Math.log2(bytes < 1024 ? 1 : bytes / 1024) + 0.5 | 0)`.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "log2 of a u64 total is far inside i32 range; clamp keeps the shift defined"
)]
fn choose_piece_length(total_length: u64) -> u32 {
    let ratio = if total_length < 1024 {
        1.0f64
    } else {
        total_length as f64 / 1024.0
    };
    let exponent = (ratio.log2() + 0.5).trunc();
    // JS shifts on 32-bit signed integers; beyond ~2 TiB that wraps negative and
    // the max() clamps to 16384 anyway. Clamping the shift to 30 keeps the
    // sensible behaviour for the whole practical range.
    let shift = if exponent < 0.0 {
        0u32
    } else if exponent > 30.0 {
        30u32
    } else {
        exponent as u32
    };
    let raw = 1i64 << shift;
    let candidate = u32::try_from(raw).unwrap_or(16_384);
    candidate.max(16_384)
}

fn hash_pieces(files: &[SourceFile], piece_length: u32) -> Result<Vec<u8>> {
    let mut pieces = Vec::new();
    let mut hasher = Sha1::new();
    let mut in_piece: u32 = 0;
    let mut buffer = vec![0u8; usize::try_from(piece_length.min(64 * 1024)).unwrap_or(16_384)];

    for file in files {
        let handle = fs::File::open(&file.fs_path)
            .with_context(|| format!("error opening {}", file.fs_path.display()))?;
        let mut reader = BufReader::new(handle);
        loop {
            let remaining = piece_length - in_piece;
            let want =
                usize::try_from(remaining.min(u32::try_from(buffer.len()).unwrap_or(16_384)))
                    .unwrap_or(buffer.len());
            let read = reader
                .read(&mut buffer[..want])
                .with_context(|| format!("error reading {}", file.fs_path.display()))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            let read_u32 = u32::try_from(read).unwrap_or(remaining);
            in_piece += read_u32;
            if in_piece == piece_length {
                pieces.extend_from_slice(hasher.finalize_reset().as_slice());
                in_piece = 0;
            }
        }
    }
    if in_piece > 0 {
        pieces.extend_from_slice(hasher.finalize().as_slice());
    }
    Ok(pieces)
}

/// Create a single-file or multi-file v1 torrent from a file or folder.
pub(crate) fn create_torrent(input: &Path, options: &CreateOptions<'_>) -> Result<CreatedTorrent> {
    let metadata =
        fs::metadata(input).with_context(|| format!("failed to stat {}", input.display()))?;

    let (name, files, single_file) = if metadata.is_dir() {
        let name = input
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .context("cannot determine folder name")?;
        let root = input.to_path_buf();
        let mut files = Vec::new();
        collect_dir_files(&root, &root, &mut files)?;
        (name, files, false)
    } else if metadata.is_file() {
        let name = input
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .context("cannot determine file name")?;
        let files = vec![SourceFile {
            fs_path: input.to_path_buf(),
            components: vec![name.clone()],
            length: metadata.len(),
        }];
        (name, files, true)
    } else {
        anyhow::bail!(
            "input is neither a file nor a directory: {}",
            input.display()
        );
    };

    let total_length = files
        .iter()
        .try_fold(0u64, |acc, file| acc.checked_add(file.length))
        .context("total torrent length overflowed")?;
    let piece_length = choose_piece_length(total_length);
    let pieces = hash_pieces(&files, piece_length)?;

    let info_entries = if single_file {
        vec![
            (
                "length".as_bytes().to_vec(),
                Value::Integer(i64::try_from(total_length).unwrap_or(i64::MAX)),
            ),
            (
                "name".as_bytes().to_vec(),
                Value::string(name.as_bytes().to_vec()),
            ),
            (
                "piece length".as_bytes().to_vec(),
                Value::Integer(i64::from(piece_length)),
            ),
            ("pieces".as_bytes().to_vec(), Value::Bytes(pieces)),
        ]
    } else {
        let file_values: Vec<Value> = files
            .iter()
            .map(|file| {
                Value::dict([
                    (
                        "length".as_bytes().to_vec(),
                        Value::Integer(i64::try_from(file.length).unwrap_or(i64::MAX)),
                    ),
                    (
                        "path".as_bytes().to_vec(),
                        Value::List(
                            file.components
                                .iter()
                                .map(|part| Value::Bytes(part.as_bytes().to_vec()))
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect();
        vec![
            ("files".as_bytes().to_vec(), Value::List(file_values)),
            (
                "name".as_bytes().to_vec(),
                Value::string(name.as_bytes().to_vec()),
            ),
            (
                "piece length".as_bytes().to_vec(),
                Value::Integer(i64::from(piece_length)),
            ),
            ("pieces".as_bytes().to_vec(), Value::Bytes(pieces)),
        ]
    };

    let mut info_map = std::collections::BTreeMap::new();
    for (key, value) in info_entries {
        info_map.insert(key, value);
    }
    let info = Value::Dict(info_map);
    let info_bytes = bencode::encode(&info);
    let info_hash = hex_encode(Sha1::digest(&info_bytes).as_slice());

    let trackers: Vec<String> = match options.announce {
        Some(single) => vec![single.to_owned()],
        None => DEFAULT_TRACKERS.iter().map(|s| (*s).to_owned()).collect(),
    };

    let mut top_map = std::collections::BTreeMap::new();
    if let Some(first) = trackers.first() {
        top_map.insert(
            b"announce".to_vec(),
            Value::string(first.as_bytes().to_vec()),
        );
        let announce_list = Value::List(
            trackers
                .iter()
                .map(|tracker| Value::List(vec![Value::string(tracker.as_bytes().to_vec())]))
                .collect(),
        );
        top_map.insert(b"announce-list".to_vec(), announce_list);
    }
    top_map.insert(
        b"created by".to_vec(),
        Value::string(options.created_by.as_bytes().to_vec()),
    );
    top_map.insert(
        b"creation date".to_vec(),
        Value::Integer(options.creation_date),
    );
    top_map.insert(b"encoding".to_vec(), Value::string("UTF-8"));
    top_map.insert(b"info".to_vec(), info);
    let bytes = bencode::encode(&Value::Dict(top_map));

    Ok(CreatedTorrent {
        bytes,
        info_hash,
        name,
        trackers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_length_matches_piece_length_package() {
        assert_eq!(choose_piece_length(0), 16_384);
        assert_eq!(choose_piece_length(1024), 16_384);
        assert_eq!(choose_piece_length(362_017), 16_384);
        assert_eq!(choose_piece_length(512 * 1024), 16_384);
        assert_eq!(choose_piece_length(1024 * 1024), 16_384);
        assert_eq!(choose_piece_length(1024 * 1024 * 1024), 1_048_576);
        assert_eq!(choose_piece_length(256 * 1024 * 1024), 262_144);
    }

    #[test]
    fn junk_filter_matches_junk_package() {
        let cases = [
            (".DS_Store", true),
            ("._resource", true),
            ("Thumbs.db", true),
            ("Desktop.ini", true),
            ("backup~", true),
            ("Icon\r", true),
            ("@eaDir", true),
            ("normal.txt", false),
            ("notes.txt", false),
            ("thumbs.db", false),
        ];
        for (name, junk) in cases {
            assert_eq!(is_junk(name), junk, "name: {name}");
        }
    }

    #[test]
    fn creates_single_file_torrent_with_expected_info_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.txt");
        fs::write(&file, b"hello torrent world\n").unwrap();
        let options = CreateOptions {
            announce: Some("udp://tracker.example:80/announce"),
            created_by: "unit-test",
            creation_date: 1_700_000_000,
        };
        let created = create_torrent(&file, &options).unwrap();
        let parsed = crate::torrent::parse_torrent_bytes(&created.bytes).unwrap();
        assert_eq!(parsed.info_hash, created.info_hash);
        assert_eq!(parsed.name, "hello.txt");
        assert_eq!(parsed.length, 20);
        assert_eq!(parsed.piece_length, 16_384);
        assert_eq!(parsed.pieces.len(), 1);
        assert_eq!(parsed.announce, vec!["udp://tracker.example:80/announce"]);
        assert_eq!(parsed.created_by.as_deref(), Some("unit-test"));
        assert_eq!(parsed.created, Some(1_700_000_000));
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "hello.txt");
    }

    #[test]
    fn multi_file_info_hash_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pack");
        fs::create_dir_all(folder.join("sub")).unwrap();
        fs::write(folder.join("b.txt"), b"bb").unwrap();
        fs::write(folder.join("sub").join("a.txt"), b"a").unwrap();
        fs::write(folder.join("Thumbs.db"), b"junk").unwrap();
        fs::write(folder.join(".hidden"), b"hidden").unwrap();
        let created = create_torrent(&folder, &CreateOptions::default()).unwrap();
        let parsed = crate::torrent::parse_torrent_bytes(&created.bytes).unwrap();
        assert_eq!(parsed.info_hash, created.info_hash);
        assert_eq!(parsed.name, "pack");
        assert_eq!(parsed.length, 3);
        assert_eq!(
            parsed.files.len(),
            2,
            "hidden and junk files must be skipped"
        );
        assert_eq!(
            parsed.files[0].path,
            format!("pack{}b.txt", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(
            parsed.files[1].path,
            format!(
                "pack{}sub{}a.txt",
                std::path::MAIN_SEPARATOR,
                std::path::MAIN_SEPARATOR
            )
        );
    }
}
