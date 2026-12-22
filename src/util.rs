use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

/// Characters that JavaScript's `encodeURIComponent` leaves unescaped.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// `trrnt` version, sourced from Cargo.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// JavaScript-compatible `encodeURIComponent`.
pub(crate) fn encode_uri_component(input: &str) -> String {
    utf8_percent_encode(input, URI_COMPONENT).to_string()
}

/// JavaScript-compatible `decodeURIComponent`: rejects malformed escapes and
/// malformed UTF-8 the way the JS built-in throws `URIError`.
pub(crate) fn decode_uri_component(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let valid = bytes.len() >= index + 3
                && bytes[index + 1].is_ascii_hexdigit()
                && bytes[index + 2].is_ascii_hexdigit();
            if !valid {
                return Err("URI malformed".to_owned());
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    match percent_decode_str(input).decode_utf8() {
        Ok(cow) => Ok(cow.into_owned()),
        Err(error) => {
            let _ = error;
            Err("URI malformed".to_owned())
        }
    }
}

/// The header filename encoding used by webtorrent's server (RFC 5987).
pub(crate) fn encode_rfc5987(input: &str) -> String {
    encode_uri_component(input)
        .replace('\'', "%27")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('*', "%2A")
        .replace("%7C", "|")
        .replace("%60", "`")
        .replace("%5E", "^")
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        let hi = usize::from(byte >> 4);
        let lo = usize::from(byte & 0x0f);
        out.push(char::from(HEX[hi]));
        out.push(char::from(HEX[lo]));
    }
    out
}

/// Decode a 32-character base32 info hash (RFC 4648 alphabet, no padding),
/// matching the `thirty-two` package used by `magnet-uri`.
pub(crate) fn base32_decode_20(input: &str) -> Option<[u8; 20]> {
    if input.len() != 32 {
        return None;
    }
    let mut out = [0u8; 20];
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    let mut out_index = 0usize;
    for ch in input.chars() {
        let lower = ch.to_ascii_lowercase();
        let code = u32::from(lower);
        let value: u32 = if lower.is_ascii_lowercase() {
            code - u32::from('a')
        } else if ('2'..='7').contains(&lower) {
            code - u32::from('2') + 26
        } else {
            return None;
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[out_index] = u8::try_from((buffer >> bits) & 0xff).ok()?;
            out_index += 1;
        }
    }
    if out_index == 20 { Some(out) } else { None }
}

/// `prettier-bytes` (decimal units) — the exact formatter the JS CLI uses.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "byte counts and clamped exponent fit f64/usize; matches the JS f64 formatter output"
)]
pub(crate) fn prettier_bytes(num: f64) -> String {
    const UNITS: [&str; 9] = ["B", "KB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"];
    let neg = num < 0.0;
    let num = if neg { -num } else { num };
    let sign = if neg { "-" } else { "" };
    if num < 1.0 {
        return format!("{sign}{num} B");
    }
    let exponent = ((num.ln() / 1000f64.ln()).floor().clamp(0.0, 8.0)) as usize;
    let scaled = num / 1000f64.powi(exponent as i32);
    let unit = UNITS[exponent];
    if scaled >= 10.0 || scaled.fract() == 0.0 {
        format!("{sign}{scaled:.0} {unit}")
    } else {
        format!("{sign}{scaled:.1} {unit}")
    }
}

/// Convenience wrapper for the u64 byte counters librqbit exposes.
pub(crate) fn prettier_bytes_u64(num: u64) -> String {
    prettier_bytes(u64_to_f64(num))
}

#[expect(
    clippy::as_conversions,
    reason = "u64 byte counts are all below 2^53 in practice; the JS original used f64 for every number"
)]
pub(crate) fn u64_to_f64(num: u64) -> f64 {
    num as f64
}

pub(crate) fn f64_to_u64(num: f64) -> u64 {
    if !num.is_finite() || num <= 0.0 {
        return 0;
    }
    format!("{:.0}", num.floor())
        .parse::<u64>()
        .unwrap_or(u64::MAX)
}

/// `moment.duration(...).humanize()` thresholds (the default locale).
pub(crate) fn humanize_seconds(total_f64: f64) -> String {
    let s = total_f64.max(0.0);
    if s < 45.0 {
        return "a few seconds".to_owned();
    }
    let minutes = (s / 60.0).round();
    if s < 90.0 {
        return "a minute".to_owned();
    }
    if minutes < 45.0 {
        return format!("{minutes:.0} minutes");
    }
    if minutes < 90.0 {
        return "an hour".to_owned();
    }
    let hours = minutes / 60.0;
    if hours < 22.0 {
        return format!("{hours:.0} hours");
    }
    if hours < 36.0 {
        return "a day".to_owned();
    }
    let days = hours / 24.0;
    if days < 26.0 {
        return format!("{days:.0} days");
    }
    if days < 45.0 {
        return "a month".to_owned();
    }
    if days < 320.0 {
        return format!("{:.0} months", days / 30.0);
    }
    if days < 548.0 {
        return "a year".to_owned();
    }
    format!("{:.0} years", days / 365.0)
}

/// Format a Unix timestamp (whole seconds) the way `new Date(secs * 1000).toISOString()`
/// does in JavaScript, including extended `+YYYYYY` years.
/// Returns `None` when the timestamp falls outside the JS Date valid range
/// (in which case `JSON.stringify` emits `null`).
pub(crate) fn iso8601_utc_from_unix_secs(secs: i64) -> Option<String> {
    const MAX_JS_SECS: i64 = 8_640_000_000_000;
    if !(-MAX_JS_SECS..=MAX_JS_SECS).contains(&secs) {
        return None;
    }
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days, with i64 throughout.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }

    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", year.unsigned_abs())
    } else {
        format!("+{year:06}")
    };
    Some(format!(
        "{year_text}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z"
    ))
}

/// Non-loopback network address for cast devices, preferring IPv4.
pub(crate) fn network_address() -> Option<String> {
    let interfaces = if_addrs::get_if_addrs().ok()?;
    let mut fallback_v6: Option<IpAddr> = None;
    for iface in interfaces {
        let addr = iface.ip();
        if iface.is_loopback() || addr.is_loopback() || addr.is_unspecified() {
            continue;
        }
        match addr {
            IpAddr::V4(v4) if !v4.is_link_local() => return Some(v4.to_string()),
            IpAddr::V4(_) => {}
            IpAddr::V6(v6) => {
                if fallback_v6.is_none() && !v6.is_unicast_link_local() {
                    fallback_v6 = Some(addr);
                }
            }
        }
    }
    fallback_v6.map(|ip| ip.to_string())
}

/// `Math.ceil(Date.now() / 1000)` — the timestamp create-torrent writes.
pub(crate) fn unix_secs_ceil_now() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_millis());
    let secs = millis.div_ceil(1000);
    i64::try_from(secs).unwrap_or(i64::MAX)
}

pub(crate) fn runtime_seconds(start: SystemTime) -> u64 {
    start.elapsed().unwrap_or(Duration::ZERO).as_secs()
}

/// Joining a JS-style `split(' ')` list back into a shell command line.
pub(crate) fn spawn_shell_parts(parts: &[String]) -> io::Result<()> {
    let Some(program) = parts.first() else {
        return Ok(());
    };
    if program.is_empty() {
        return Ok(());
    }
    let joined = parts.join(" ");
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", &joined]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", &joined]);
        c
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn()?;
    // Dropping `child` detaches it, matching Node's spawn(...).unref().
    drop(child);
    Ok(())
}

/// Resolve a user-supplied path to an absolute path without requiring it to exist.
pub(crate) fn absolute_path(path: &str) -> PathBuf {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map_or(p.clone(), |cwd| cwd.join(p))
    }
}

/// Anchored M-SEARCH / SSDP and Kodi helpers share this small percent-safe
/// path comparison.
pub(crate) fn path_to_slash(path: &std::path::Path) -> String {
    let mut out = String::new();
    for (index, component) in path.components().enumerate() {
        if index > 0 {
            out.push('/');
        }
        out.push_str(&component.as_os_str().to_string_lossy());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prettier_bytes_matches_js_reference() {
        let cases = [
            (0.0, "0 B"),
            (1.0, "1 B"),
            (999.0, "999 B"),
            (1000.0, "1 KB"),
            (1234.0, "1.2 KB"),
            (16384.0, "16 KB"),
            (999_999.0, "1000 KB"),
            (1_000_000.0, "1 MB"),
            (362_017.0, "362 KB"),
            (12_345_678.0, "12 MB"),
            (1_500_000_000.0, "1.5 GB"),
        ];
        for (input, expected) in cases {
            assert_eq!(prettier_bytes(input), expected, "input: {input}");
        }
    }

    #[test]
    fn uri_component_round_trips_and_matches_js_rules() {
        assert_eq!(encode_uri_component("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
        assert_eq!(encode_uri_component("!~*'()-_."), "!~*'()-_.");
        assert_eq!(
            decode_uri_component("Leaves+of+Grass%20by").unwrap(),
            "Leaves+of+Grass by"
        );
        assert!(decode_uri_component("bad%2").is_err());
        assert!(decode_uri_component("%E0%A4%A").is_err());
    }

    #[test]
    fn iso8601_formats_like_js_date() {
        assert_eq!(
            iso8601_utc_from_unix_secs(1_375_363_666).unwrap(),
            "2013-08-01T13:27:46.000Z"
        );
        assert_eq!(
            iso8601_utc_from_unix_secs(0).unwrap(),
            "1970-01-01T00:00:00.000Z"
        );
        assert_eq!(
            iso8601_utc_from_unix_secs(0).unwrap().len(),
            "1970-01-01T00:00:00.000Z".len()
        );
    }

    #[test]
    fn base32_decodes_infohash() {
        // Known pair from the BitTorrent ecosystem (lowercase base32 → hex).
        let hex = "d2474e86c95b19b8bcfdb92bc12c9d44667cfa36";
        let base32 = "2jdu5bwjlmm3rph5xev4cle5irthz6rw";
        let decoded = base32_decode_20(base32).unwrap();
        assert_eq!(hex_encode(&decoded), hex);
    }

    #[test]
    fn humanize_thresholds() {
        assert_eq!(humanize_seconds(3.0), "a few seconds");
        assert_eq!(humanize_seconds(70.0), "a minute");
        assert_eq!(humanize_seconds(15.0 * 60.0), "15 minutes");
        assert_eq!(humanize_seconds(3.0 * 3600.0), "3 hours");
        assert_eq!(humanize_seconds(50.0 * 24.0 * 3600.0), "2 months");
    }
}
