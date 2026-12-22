use std::fs;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow};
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
        || name.eq_ignore_ascii_case("icon\r")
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

const PARALLEL_HASH_MIN_BYTES: u64 = 8 * 1024 * 1024;
const MAX_HASH_THREADS: usize = 8;

fn pieces_capacity(total_length: u64, piece_length: u32) -> usize {
    let piece_count = total_length.div_ceil(u64::from(piece_length));
    usize::try_from(piece_count)
        .unwrap_or(usize::MAX)
        .saturating_mul(20)
}

fn hash_single_file_parallel(
    file: &SourceFile,
    piece_length: u32,
    total_length: u64,
    threads: usize,
) -> Result<Vec<u8>> {
    let piece_length_u64 = u64::from(piece_length);
    let piece_count = total_length.div_ceil(piece_length_u64);
    let piece_count = usize::try_from(piece_count).context("torrent has too many pieces")?;
    let path = &file.fs_path;
    let results: Vec<Result<Vec<u8>>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for thread_index in 0..threads {
            let start_piece = piece_count * thread_index / threads;
            let end_piece = piece_count * (thread_index + 1) / threads;
            if start_piece == end_piece {
                continue;
            }
            handles.push(scope.spawn(move || -> Result<Vec<u8>> {
                let mut handle = fs::File::open(path)
                    .with_context(|| format!("error opening {}", path.display()))?;
                let start_offset = u64::try_from(start_piece)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(piece_length_u64);
                if start_offset > 0 {
                    handle
                        .seek(SeekFrom::Start(start_offset))
                        .with_context(|| format!("error seeking {}", path.display()))?;
                }
                let buffer_len =
                    usize::try_from(piece_length_u64.min(1024 * 1024)).unwrap_or(16_384);
                let mut buffer = vec![0u8; buffer_len];
                let mut hasher = Sha1::new();
                let mut output = Vec::with_capacity((end_piece - start_piece).saturating_mul(20));
                for piece_index in start_piece..end_piece {
                    let piece_start = u64::try_from(piece_index)
                        .unwrap_or(u64::MAX)
                        .saturating_mul(piece_length_u64);
                    let mut remaining = usize::try_from(
                        total_length
                            .saturating_sub(piece_start)
                            .min(piece_length_u64),
                    )
                    .unwrap_or(usize::MAX);
                    while remaining > 0 {
                        let want = remaining.min(buffer_len);
                        handle
                            .read_exact(&mut buffer[..want])
                            .with_context(|| format!("error reading {}", path.display()))?;
                        hasher.update(&buffer[..want]);
                        remaining -= want;
                    }
                    output.extend_from_slice(hasher.finalize_reset().as_slice());
                }
                Ok(output)
            }));
        }
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow!("hashing thread panicked")))
            })
            .collect()
    });
    let mut pieces = Vec::with_capacity(pieces_capacity(total_length, piece_length));
    for result in results {
        pieces.extend_from_slice(&result?);
    }
    Ok(pieces)
}

fn hash_pieces(files: &[SourceFile], piece_length: u32, total_length: u64) -> Result<Vec<u8>> {
    if files.len() == 1 && total_length >= PARALLEL_HASH_MIN_BYTES {
        let piece_count = total_length.div_ceil(u64::from(piece_length));
        let threads = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(MAX_HASH_THREADS)
            .min(usize::try_from(piece_count).unwrap_or(usize::MAX));
        if threads > 1 {
            return hash_single_file_parallel(&files[0], piece_length, total_length, threads);
        }
    }

    let mut pieces = Vec::with_capacity(pieces_capacity(total_length, piece_length));
    let mut hasher = Sha1::new();
    let mut in_piece: u32 = 0;
    let mut buffer = vec![0u8; usize::try_from(piece_length.min(1024 * 1024)).unwrap_or(16_384)];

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
    let pieces = hash_pieces(&files, piece_length, total_length)?;
    let pieces_len = pieces.len();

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

    let mut bytes = Vec::with_capacity(pieces_len.saturating_add(2048));
    bytes.push(b'd');
    let mut info_range = None;
    for (key, value) in &top_map {
        bytes.extend_from_slice(key.len().to_string().as_bytes());
        bytes.push(b':');
        bytes.extend_from_slice(key);
        let value_start = bytes.len();
        bencode::encode_into(value, &mut bytes);
        if key.as_slice() == b"info".as_slice() {
            info_range = Some(value_start..bytes.len());
        }
    }
    bytes.push(b'e');
    let info_range = info_range.context("created torrent is missing its info dictionary")?;
    let info_hash = hex_encode(Sha1::digest(&bytes[info_range]).as_slice());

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
    fn parallel_single_file_hashing_matches_piece_digests() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("large.bin");
        let size = 8 * 1024 * 1024 + 1234;
        let pattern: Vec<u8> = (0u8..=250).collect();
        let data: Vec<u8> = pattern.iter().copied().cycle().take(size).collect();
        fs::write(&file, &data).unwrap();
        let created = create_torrent(&file, &CreateOptions::default()).unwrap();
        let parsed = crate::torrent::parse_torrent_bytes(&created.bytes).unwrap();
        let piece_length = usize::try_from(parsed.piece_length).unwrap_or(0);
        let expected: Vec<String> = data
            .chunks(piece_length)
            .map(|chunk| hex_encode(Sha1::digest(chunk).as_slice()))
            .collect();
        assert_eq!(parsed.pieces, expected);
        assert_eq!(parsed.info_hash, created.info_hash);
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
