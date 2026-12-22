use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value as Json, json};
use sha1::{Digest, Sha1};

use crate::bencode::{self, Value};
use crate::util::{
    base32_decode_20, decode_uri_component, encode_uri_component, hex_encode,
    iso8601_utc_from_unix_secs,
};

/// Errors from parsing a torrent identifier or torrent file.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TorrentError {
    #[error("{0}")]
    Message(String),
    #[error("failed to read torrent file {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

impl TorrentError {
    fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

/// A torrent file entry in `parse-torrent` shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedFile {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) length: u64,
    pub(crate) offset: u64,
}

/// Parsed `.torrent` metainfo matching the fields `parse-torrent` exposes.
#[derive(Debug, Clone)]
pub(crate) struct ParsedTorrent {
    pub(crate) name: String,
    pub(crate) announce: Vec<String>,
    pub(crate) info_hash: String,
    pub(crate) private: Option<bool>,
    pub(crate) created: Option<i64>,
    pub(crate) created_by: Option<String>,
    pub(crate) comment: Option<String>,
    pub(crate) url_list: Vec<String>,
    pub(crate) files: Vec<ParsedFile>,
    pub(crate) length: u64,
    pub(crate) piece_length: u64,
    pub(crate) last_piece_length: u64,
    pub(crate) pieces: Vec<String>,
}

struct InfoMeta {
    name: String,
    piece_length: u64,
    pieces: Vec<u8>,
    files: Option<Vec<InfoFile>>,
    length: Option<u64>,
    private: Option<bool>,
}

struct InfoFile {
    length: u64,
    path: Vec<String>,
}

fn require<'a>(value: Option<&'a Value>, field: &str) -> Result<&'a Value, TorrentError> {
    value
        .ok_or_else(|| TorrentError::message(format!("Torrent is missing required field: {field}")))
}

fn bytes_to_string(value: &Value) -> String {
    value.as_lossy_string().unwrap_or_default()
}

/// Parse the `info` dictionary with the same required-field checks as
/// `parse-torrent`.
fn parse_info(info: &Value) -> Result<InfoMeta, TorrentError> {
    let info_dict = info
        .as_dict()
        .ok_or_else(|| TorrentError::message("Torrent is missing required field: info"))?;

    let name_value = info_dict
        .get(b"name.utf-8".as_slice())
        .or_else(|| info_dict.get(b"name".as_slice()));
    let name = bytes_to_string(require(name_value, "info.name")?);

    let piece_length_value = require(
        info_dict.get(b"piece length".as_slice()),
        "info['piece length']",
    )?;
    let piece_length = piece_length_value
        .as_integer()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| TorrentError::message("Torrent has invalid field: info['piece length']"))?;

    let pieces = require(info_dict.get(b"pieces".as_slice()), "info.pieces")?
        .as_bytes()
        .ok_or_else(|| TorrentError::message("Torrent has invalid field: info.pieces"))?
        .to_vec();

    let private = info_dict
        .get(b"private".as_slice())
        .map(|value| match value {
            Value::Integer(n) => *n != 0,
            _ => true,
        });

    let files = match info_dict.get(b"files".as_slice()) {
        Some(files_value) => {
            let list = files_value
                .as_list()
                .ok_or_else(|| TorrentError::message("Torrent has invalid field: info.files"))?;
            let mut files = Vec::with_capacity(list.len());
            for file in list {
                let file_dict = file.as_dict().ok_or_else(|| {
                    TorrentError::message("Torrent has invalid field: info.files[0]")
                })?;
                let length = require(file_dict.get(b"length".as_slice()), "info.files[0].length")?
                    .as_integer()
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| {
                        TorrentError::message("Torrent has invalid field: info.files[0].length")
                    })?;
                let path_value = require(
                    file_dict
                        .get(b"path.utf-8".as_slice())
                        .or_else(|| file_dict.get(b"path".as_slice())),
                    "info.files[0].path",
                )?;
                let path_list = path_value.as_list().ok_or_else(|| {
                    TorrentError::message("Torrent has invalid field: info.files[0].path")
                })?;
                let path = path_list.iter().map(bytes_to_string).collect::<Vec<_>>();
                files.push(InfoFile { length, path });
            }
            Some(files)
        }
        None => None,
    };

    let length = if files.is_none() {
        let length = require(info_dict.get(b"length".as_slice()), "info.length")?
            .as_integer()
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| TorrentError::message("Torrent has invalid field: info.length"))?;
        Some(length)
    } else {
        None
    };

    Ok(InfoMeta {
        name,
        piece_length,
        pieces,
        files,
        length,
        private,
    })
}

fn collect_announce(top: &BTreeMap<Vec<u8>, Value>) -> Vec<String> {
    let mut announce = Vec::new();
    if let Some(Value::List(outer)) = top.get(b"announce-list".as_slice())
        && !outer.is_empty()
    {
        for inner in outer {
            match inner {
                Value::List(urls) => announce.extend(urls.iter().map(bytes_to_string)),
                Value::Bytes(_) => announce.push(bytes_to_string(inner)),
                _ => {}
            }
        }
    } else if let Some(value) = top.get(b"announce".as_slice()) {
        announce.push(bytes_to_string(value));
    }
    dedup_preserving_order(announce)
}

fn collect_url_list(top: &BTreeMap<Vec<u8>, Value>) -> Vec<String> {
    let mut url_list = Vec::new();
    match top.get(b"url-list".as_slice()) {
        Some(Value::Bytes(bytes)) => {
            if !bytes.is_empty() {
                url_list.push(String::from_utf8_lossy(bytes).into_owned());
            }
        }
        Some(Value::List(items)) => {
            for item in items {
                if let Some(bytes) = item.as_bytes() {
                    url_list.push(String::from_utf8_lossy(bytes).into_owned());
                }
            }
        }
        _ => {}
    }
    dedup_preserving_order(url_list)
}

fn dedup_preserving_order(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

/// Parse `.torrent` bytes the way `parseTorrent(Buffer)` does.
pub(crate) fn parse_torrent_bytes(bytes: &[u8]) -> Result<ParsedTorrent, TorrentError> {
    let value = bencode::decode(bytes).map_err(|e| TorrentError::message(e.to_string()))?;
    let top = match &value {
        Value::Dict(map) => map,
        _ => {
            return Err(TorrentError::message(
                "Torrent is missing required field: info",
            ));
        }
    };

    let info_value = require(top.get(b"info".as_slice()), "info")?;
    let meta = parse_info(info_value)?;

    // `parse-torrent` re-encodes the info dict (sorted keys) before hashing.
    let info_bytes = bencode::encode(info_value);
    let mut hasher = Sha1::new();
    hasher.update(&info_bytes);
    let digest = hasher.finalize();
    let info_hash = hex_encode(&digest);

    let created = top
        .get(b"creation date".as_slice())
        .and_then(|v| v.as_integer())
        .filter(|&n| n != 0);
    let created_by = top.get(b"created by".as_slice()).map(bytes_to_string);
    let comment = top.get(b"comment".as_slice()).map(bytes_to_string);

    let mut files = Vec::new();
    let mut offset = 0u64;
    let mut length = 0u64;
    match &meta.files {
        Some(entries) => {
            for entry in entries {
                let mut parts = Vec::with_capacity(entry.path.len() + 1);
                parts.push(meta.name.clone());
                parts.extend(entry.path.iter().cloned());
                let name = parts.last().cloned().unwrap_or_default();
                let path = parts.join(std::path::MAIN_SEPARATOR_STR);
                files.push(ParsedFile {
                    path,
                    name,
                    length: entry.length,
                    offset,
                });
                offset = offset.saturating_add(entry.length);
                length = offset;
            }
        }
        None => {
            let single_length = meta.length.unwrap_or(0);
            files.push(ParsedFile {
                path: meta.name.clone(),
                name: meta.name.clone(),
                length: single_length,
                offset: 0,
            });
            length = single_length;
        }
    }

    let piece_length = meta.piece_length;
    let last_piece_length = if piece_length == 0 {
        0
    } else {
        let last = files
            .last()
            .map_or(0, |f| f.offset.saturating_add(f.length));
        match last % piece_length {
            0 if last > 0 => piece_length,
            0 => 0,
            remainder => remainder,
        }
    };

    let pieces = meta
        .pieces
        .chunks(20)
        .map(hex_encode)
        .collect::<Vec<String>>();

    Ok(ParsedTorrent {
        name: meta.name,
        announce: collect_announce(top),
        info_hash,
        private: meta.private,
        created,
        created_by,
        comment,
        url_list: collect_url_list(top),
        files,
        length,
        piece_length,
        last_piece_length,
        pieces,
    })
}

/// Read and parse a `.torrent` file from disk.
pub(crate) fn parse_torrent_file(path: &Path) -> Result<ParsedTorrent, TorrentError> {
    let bytes = std::fs::read(path).map_err(|source| TorrentError::Read {
        path: path.display().to_string(),
        source,
    })?;
    parse_torrent_bytes(&bytes)
}

/// The JSON object printed by `info` (mirrors the CLI's delete of
/// `info`, `infoBuffer` and `infoHashBuffer` from parse-torrent's result).
pub(crate) fn parsed_torrent_to_json(parsed: &ParsedTorrent) -> Json {
    let mut map = Map::new();
    map.insert("name".to_owned(), Json::String(parsed.name.clone()));
    map.insert(
        "announce".to_owned(),
        Json::Array(parsed.announce.iter().cloned().map(Json::String).collect()),
    );
    map.insert(
        "infoHash".to_owned(),
        Json::String(parsed.info_hash.clone()),
    );
    if let Some(private) = parsed.private {
        map.insert("private".to_owned(), Json::Bool(private));
    }
    if let Some(created) = parsed.created {
        let value = iso8601_utc_from_unix_secs(created).map_or(Json::Null, Json::String);
        map.insert("created".to_owned(), value);
    }
    if let Some(created_by) = &parsed.created_by {
        map.insert("createdBy".to_owned(), Json::String(created_by.clone()));
    }
    if let Some(comment) = &parsed.comment {
        map.insert("comment".to_owned(), Json::String(comment.clone()));
    }
    map.insert(
        "urlList".to_owned(),
        Json::Array(parsed.url_list.iter().cloned().map(Json::String).collect()),
    );
    map.insert(
        "files".to_owned(),
        Json::Array(
            parsed
                .files
                .iter()
                .map(|file| {
                    json!({
                        "path": file.path,
                        "name": file.name,
                        "length": file.length,
                        "offset": file.offset,
                    })
                })
                .collect(),
        ),
    );
    map.insert("length".to_owned(), Json::from(parsed.length));
    map.insert("pieceLength".to_owned(), Json::from(parsed.piece_length));
    map.insert(
        "lastPieceLength".to_owned(),
        Json::from(parsed.last_piece_length),
    );
    map.insert(
        "pieces".to_owned(),
        Json::Array(parsed.pieces.iter().cloned().map(Json::String).collect()),
    );
    Json::Object(map)
}

/// `Number(value)` for magnet `ix` values; `None` represents JS `NaN`/`Infinity`
/// (serialized as JSON `null`).
fn js_number(text: &str) -> Option<Json> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(Json::from(0));
    }
    let (radix, digits) = if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        (16, rest)
    } else {
        (10, trimmed)
    };
    let value = if radix == 16 {
        i64::from_str_radix(digits, 16)
            .ok()
            .and_then(|n| n.to_string().parse::<f64>().ok())
    } else {
        trimmed.parse::<f64>().ok()
    }?;
    if !value.is_finite() {
        return None;
    }
    if value.fract() == 0.0
        && value.abs() <= 9_007_199_254_740_991.0
        && let Ok(integer) = value.to_string().parse::<i64>()
    {
        return Some(Json::from(integer));
    }
    serde_json::Number::from_f64(value).map(Json::Number)
}

fn js_parse_int_prefix(text: &str) -> Option<i64> {
    let trimmed = text.trim_start();
    let mut chars = trimmed.chars().peekable();
    let sign = match chars.peek() {
        Some('-') => {
            chars.next();
            -1i64
        }
        Some('+') => {
            chars.next();
            1i64
        }
        _ => 1i64,
    };
    let digits: String = chars.take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().map(|n| n * sign)
}

fn parse_bep53_range(text: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for group in text.split(',') {
        let parts: Vec<&str> = group.split('-').collect();
        let Some(start) = parts.first().and_then(|s| js_parse_int_prefix(s)) else {
            continue;
        };
        let end = parts
            .get(1)
            .and_then(|s| js_parse_int_prefix(s))
            .unwrap_or(start);
        if end >= start {
            for value in start..=end {
                out.push(value);
            }
        }
    }
    out
}

fn json_to_strings(value: &Json) -> Vec<String> {
    match value {
        Json::String(s) => vec![s.clone()],
        Json::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn dedup_json_strings(items: Vec<String>) -> Json {
    Json::Array(
        dedup_preserving_order(items)
            .into_iter()
            .map(Json::String)
            .collect(),
    )
}

/// Decode a magnet URI to the JSON `parse-torrent` returns after the CLI
/// removes `infoHashBuffer`.
pub(crate) fn magnet_to_json(uri: &str) -> Result<Json, TorrentError> {
    let mut map = Map::new();
    let data = uri
        .split_once("magnet:?")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let params: Vec<&str> = if data.is_empty() {
        Vec::new()
    } else {
        data.split('&').collect()
    };

    for param in params {
        let mut split = param.split('=');
        let (Some(key), Some(val), None) = (split.next(), split.next(), split.next()) else {
            continue;
        };
        let decoded: Json = match key {
            "dn" => {
                let mut text = decode_uri_component(val).map_err(TorrentError::message)?;
                text = text.replace('+', " ");
                Json::String(text)
            }
            "tr" | "xs" | "as" | "ws" => {
                Json::String(decode_uri_component(val).map_err(TorrentError::message)?)
            }
            "kt" => {
                let decoded = decode_uri_component(val).map_err(TorrentError::message)?;
                Json::Array(
                    decoded
                        .split('+')
                        .map(|s| Json::String(s.to_owned()))
                        .collect(),
                )
            }
            "ix" => js_number(val).unwrap_or(Json::Null),
            "so" => {
                let decoded = decode_uri_component(val).map_err(TorrentError::message)?;
                Json::Array(
                    parse_bep53_range(&decoded)
                        .into_iter()
                        .map(Json::from)
                        .collect(),
                )
            }
            _ => Json::String(val.to_owned()),
        };
        match map.get_mut(key) {
            Some(Json::Array(existing)) => existing.push(decoded),
            Some(existing) => {
                let previous = existing.clone();
                *existing = Json::Array(vec![previous, decoded]);
            }
            None => {
                map.insert(key.to_owned(), decoded);
            }
        }
    }

    // Convenience fields, mirroring magnet-uri's insertion order.
    if let Some(xt) = map.get("xt").cloned() {
        let xts = json_to_string_values(&xt);
        let mut info_hash: Option<String> = None;
        for xt in xts {
            if let Some(rest) = xt.strip_prefix("urn:btih:") {
                if rest.len() >= 40 && rest.as_bytes()[..40].iter().all(u8::is_ascii_hexdigit) {
                    info_hash = Some(rest[..40].to_ascii_lowercase());
                } else if rest.len() >= 32
                    && rest.as_bytes()[..32]
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric())
                {
                    if let Some(bytes) = base32_decode_20(&rest[..32]) {
                        info_hash = Some(hex_encode(&bytes));
                    }
                }
            }
        }
        if let Some(info_hash) = info_hash {
            map.insert("infoHash".to_owned(), Json::String(info_hash));
        }
    }

    if let Some(dn) = map.get("dn").cloned() {
        map.insert("name".to_owned(), dn);
    }
    if let Some(kt) = map.get("kt").cloned() {
        map.insert("keywords".to_owned(), kt);
    }

    let mut announce = Vec::new();
    if let Some(tr) = map.get("tr") {
        announce.extend(json_to_strings(tr));
    }
    map.insert("announce".to_owned(), dedup_json_strings(announce));

    let mut url_list = Vec::new();
    if let Some(as_value) = map.get("as") {
        url_list.extend(json_to_strings(as_value));
    }
    if let Some(ws) = map.get("ws") {
        url_list.extend(json_to_strings(ws));
    }
    map.insert("urlList".to_owned(), dedup_json_strings(url_list));

    let mut peer_addresses = Vec::new();
    if let Some(xpe) = map.get("x.pe") {
        peer_addresses.extend(json_to_strings(xpe));
    }
    map.insert(
        "peerAddresses".to_owned(),
        dedup_json_strings(peer_addresses),
    );

    if !map.contains_key("infoHash") {
        return Err(TorrentError::message("Invalid torrent identifier"));
    }
    Ok(Json::Object(map))
}

fn json_to_string_values(value: &Json) -> Vec<String> {
    match value {
        Json::String(s) => vec![s.clone()],
        Json::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Normalize a torrent identifier into a magnet URI when it is a bare info
/// hash (hex or base32); everything else is returned unchanged.
pub(crate) fn normalize_torrent_id(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("magnet:?xt=urn:btih:{}", trimmed.to_ascii_lowercase());
    }
    if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        if let Some(bytes) = base32_decode_20(trimmed) {
            return format!("magnet:?xt=urn:btih:{}", hex_encode(&bytes));
        }
    }
    input.to_owned()
}

fn is_magnet(input: &str) -> bool {
    input.starts_with("magnet:") || input.starts_with("stream-magnet:")
}

fn is_info_hash(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    let hex = trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
    let base32 = trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_alphanumeric());
    if hex || base32 { Some(trimmed) } else { None }
}

/// Produce the JSON document for `trrnt info <torrent-id>`.
pub(crate) fn info_json_for_identifier(identifier: &str) -> Result<Json, TorrentError> {
    if is_magnet(identifier) {
        return magnet_to_json(identifier);
    }
    if let Some(hash) = is_info_hash(identifier) {
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        return magnet_to_json(&magnet);
    }
    let parsed = parse_torrent_file(Path::new(identifier))?;
    Ok(parsed_torrent_to_json(&parsed))
}

/// Build a magnet URI matching `magnet-uri` encode for the pieces we expose.
pub(crate) fn build_magnet_uri(
    info_hash: &str,
    name: Option<&str>,
    trackers: &[String],
    url_list: &[String],
) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!("xt=urn:btih:{info_hash}"));
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        let encoded = encode_uri_component(name).replace("%20", "+");
        parts.push(format!("dn={encoded}"));
    }
    for tracker in trackers {
        parts.push(format!("tr={}", encode_uri_component(tracker)));
    }
    for url in url_list {
        parts.push(format!("ws={}", encode_uri_component(url)));
    }
    format!("magnet:?{}", parts.join("&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAVES_MAGNET: &str = "magnet:?xt=urn:btih:d2474e86c95b19b8bcfdb92bc12c9d44667cfa36&dn=Leaves+of+Grass+by+Walt+Whitman.epub&tr=http%3A%2F%2Ftracker.example.com%2Fannounce&tr=http%3A%2F%2Ftracker.example2.com%2Fannounce&tr=udp%3A%2F%2Ftracker.example3.com%3A3310%2Fannounce&tr=udp%3A%2F%2Ftracker.example4.com%3A80&tr=udp%3A%2F%2Ftracker.example5.com%3A80&tr=udp%3A%2F%2Ftracker.example6.com%3A80";

    #[test]
    fn magnet_json_matches_golden_shape() {
        let parsed = magnet_to_json(LEAVES_MAGNET).unwrap();
        let object = parsed.as_object().unwrap();
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "xt",
                "dn",
                "tr",
                "infoHash",
                "name",
                "announce",
                "urlList",
                "peerAddresses"
            ]
        );
        assert_eq!(
            object["infoHash"],
            "d2474e86c95b19b8bcfdb92bc12c9d44667cfa36"
        );
        assert_eq!(object["name"], "Leaves of Grass by Walt Whitman.epub");
        assert_eq!(object["announce"].as_array().unwrap().len(), 6);
        assert_eq!(object["urlList"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn direct_hex_info_hash_resolves() {
        let parsed = info_json_for_identifier("d2474e86c95b19b8bcfdb92bc12c9d44667cfa36").unwrap();
        let object = parsed.as_object().unwrap();
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["xt", "infoHash", "announce", "urlList", "peerAddresses"]
        );
    }

    #[test]
    fn base32_magnet_resolves() {
        let magnet = "magnet:?xt=urn:btih:2jdu5bwjlmm3rph5xev4cle5irthz6rw";
        let parsed = magnet_to_json(magnet).unwrap();
        assert_eq!(
            parsed["infoHash"],
            "d2474e86c95b19b8bcfdb92bc12c9d44667cfa36"
        );
    }

    #[test]
    fn magnet_without_infohash_is_invalid() {
        assert!(magnet_to_json("magnet:?dn=OnlyName").is_err());
    }

    #[test]
    fn build_magnet_uri_encodes_name_like_encode_uri_component() {
        let uri = build_magnet_uri(
            "abc",
            Some("My File (1).txt"),
            &["udp://x:80/announce".to_owned()],
            &[],
        );
        assert_eq!(
            uri,
            "magnet:?xt=urn:btih:abc&dn=My+File+(1).txt&tr=udp%3A%2F%2Fx%3A80%2Fannounce"
        );
    }

    #[test]
    fn normalize_torrent_id_handles_bare_hashes() {
        let hex = "D2474E86C95B19B8BCFDB92BC12C9D44667CFA36";
        assert_eq!(
            normalize_torrent_id(hex),
            "magnet:?xt=urn:btih:d2474e86c95b19b8bcfdb92bc12c9d44667cfa36"
        );
        assert_eq!(normalize_torrent_id("magnet:?x"), "magnet:?x");
    }

    #[test]
    fn parses_minimal_torrent_bytes() {
        let info = Value::dict([
            ("length", Value::Integer(5)),
            ("name", Value::string("hello.txt")),
            ("piece length", Value::Integer(16384)),
            ("pieces", Value::Bytes(vec![0xab; 20])),
        ]);
        let top = Value::dict([
            ("info", info.clone()),
            ("created by", Value::string("unit test")),
            ("creation date", Value::Integer(1_700_000_000)),
        ]);
        let bytes = bencode::encode(&top);
        let parsed = parse_torrent_bytes(&bytes).unwrap();
        assert_eq!(parsed.name, "hello.txt");
        assert_eq!(parsed.length, 5);
        assert_eq!(parsed.pieces, vec!["ab".repeat(20)]);
        assert_eq!(parsed.created_by.as_deref(), Some("unit test"));
        assert_eq!(parsed.created, Some(1_700_000_000));
        let json = parsed_torrent_to_json(&parsed);
        assert_eq!(json["created"], "2023-11-14T22:13:20.000Z");
        assert_eq!(
            parsed.info_hash,
            hex_encode(Sha1::digest(bencode::encode(&info)).as_slice())
        );
    }

    #[test]
    fn missing_info_name_reports_parse_torrent_error() {
        let top = Value::dict([("info", Value::dict([("length", Value::Integer(1))]))]);
        let err = parse_torrent_bytes(&bencode::encode(&top)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Torrent is missing required field: info.name"
        );
    }
}
