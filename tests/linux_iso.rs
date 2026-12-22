//! Opt-in end-to-end test against a real public Linux ISO torrent.
//!
//! Run with:
//!   cargo test --test linux_iso -- --ignored --nocapture
//!
//! Downloads the current Debian amd64 netinst ISO over BitTorrent (public DHT
//! and Debian's tracker) and verifies it against Debian's published
//! SHA256SUMS.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_trrnt");
const BT_CD_BASE: &str = "https://cdimage.debian.org/debian-cd/current/amd64/bt-cd/";
const SHA256SUMS_URL: &str = "https://cdimage.debian.org/debian-cd/current/amd64/iso-cd/SHA256SUMS";

/// Find the plain amd64 netinst torrent link in Debian's directory listing.
fn find_netinst_torrent(html: &str) -> Option<String> {
    let mut rest = html;
    while let Some(position) = rest.find("debian-") {
        rest = &rest[position..];
        let end = rest.find('"')?;
        let candidate = &rest[..end];
        if candidate.ends_with("-amd64-netinst.iso.torrent")
            && !candidate.starts_with("debian-edu-")
            && !candidate.starts_with("debian-mac-")
        {
            return Some(candidate.to_owned());
        }
        rest = &rest["debian-".len()..];
    }
    None
}

fn sha256_for<'a>(sums: &'a str, iso_name: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        (name == iso_name).then_some(hash)
    })
}

async fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "downloads a Debian netinst ISO from the public BitTorrent network"]
async fn downloads_debian_netinst_iso_and_matches_published_sha256() {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .expect("http client");

    let listing = client
        .get(BT_CD_BASE)
        .send()
        .await
        .expect("fetch Debian torrent listing")
        .text()
        .await
        .expect("listing text");
    let torrent_href = find_netinst_torrent(&listing).expect("find netinst torrent link");
    let torrent_url = format!("{BT_CD_BASE}{torrent_href}");
    let iso_name = torrent_href.trim_end_matches(".torrent").to_owned();
    eprintln!("iso: {iso_name}\ntorrent: {torrent_url}");

    let sums = client
        .get(SHA256SUMS_URL)
        .send()
        .await
        .expect("fetch SHA256SUMS")
        .text()
        .await
        .expect("SHA256SUMS text");
    let expected_sha = sha256_for(&sums, &iso_name)
        .unwrap_or_else(|| panic!("no SHA256 entry for {iso_name}"))
        .to_owned();
    eprintln!("expected sha256: {expected_sha}");

    let dir = tempfile::Builder::new()
        .prefix("trrnt-debian-iso-")
        .tempdir()
        .expect("tempdir");
    let out_dir = dir.path().join("out");

    let future = Command::new(BIN)
        .arg("download")
        .arg(&torrent_url)
        .arg("--quiet")
        .arg("--out")
        .arg(&out_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let output = tokio::time::timeout(Duration::from_secs(45 * 60), future)
        .await
        .expect("ISO download timed out")
        .expect("run trrnt download");
    assert!(
        output.status.success(),
        "trrnt download failed with {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let iso_path = out_dir.join(&iso_name);
    let metadata = std::fs::metadata(&iso_path)
        .unwrap_or_else(|error| panic!("ISO missing at {}: {error}", iso_path.display()));
    eprintln!("downloaded {} bytes", metadata.len());
    assert!(metadata.len() > 100 * 1024 * 1024, "ISO unexpectedly small");

    let actual_sha = sha256_file(&iso_path).await.expect("hash ISO");
    assert_eq!(actual_sha, expected_sha, "downloaded ISO checksum mismatch");
    eprintln!("sha256 verified: {actual_sha}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_the_plain_netinst_torrent() {
        let html = r#"
            <a href="debian-edu-13.8.0-amd64-netinst.iso.torrent">edu</a>
            <a href="debian-mac-13.8.0-amd64-netinst.iso.torrent">mac</a>
            <a href="debian-13.8.0-amd64-netinst.iso.torrent">netinst</a>
            <a href="SHA256SUMS">sums</a>
        "#;
        assert_eq!(
            find_netinst_torrent(html).as_deref(),
            Some("debian-13.8.0-amd64-netinst.iso.torrent")
        );
        assert_eq!(find_netinst_torrent("<a href=\"SHA256SUMS\">x</a>"), None);
    }

    #[test]
    fn looks_up_sha_for_exact_filename() {
        let sums = "aaa  one.iso\nbbb  two.iso\n";
        assert_eq!(sha256_for(sums, "two.iso"), Some("bbb"));
        assert_eq!(sha256_for(sums, "three.iso"), None);
    }
}
