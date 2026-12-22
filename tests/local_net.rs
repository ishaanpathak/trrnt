mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use reqwest::StatusCode;
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};

use support::{TrackerServer, free_port, wait_until};

const BIN: &str = env!("CARGO_BIN_EXE_trrnt");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

struct SeedProcess {
    child: Child,
    magnet: String,
    info_hash: String,
}

impl SeedProcess {
    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

fn info_hash_from_magnet(magnet: &str) -> String {
    magnet
        .split("urn:btih:")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no info hash in magnet: {magnet}"))
}

async fn spawn_seed(tracker: &TrackerServer, input: &Path) -> SeedProcess {
    let torrent_port = free_port();
    let mut child = Command::new(BIN)
        .arg("seed")
        .arg(input)
        .arg("--quiet")
        .arg("--announce")
        .arg(tracker.announce_url())
        .arg("--torrent-port")
        .arg(torrent_port.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn seed");

    let stdout = child.stdout.take().expect("seed stdout");
    let mut reader = tokio::io::BufReader::new(stdout);
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(20), reader.read_line(&mut line))
        .await
        .expect("timed out waiting for seed magnet line")
        .expect("read seed stdout");
    assert!(read > 0, "seed exited without printing a magnet");
    let magnet = line.trim().to_owned();
    assert!(
        magnet.starts_with("magnet:?"),
        "unexpected seed output: {magnet:?}"
    );
    let info_hash = info_hash_from_magnet(&magnet);
    assert_eq!(
        info_hash.len(),
        40,
        "magnet info hash must be a 40-char hex string"
    );

    let tracker_ref = tracker;
    let hash_ref = info_hash.clone();
    wait_until(
        Duration::from_secs(15),
        move || tracker_ref.peer_count_hex(&hash_ref) >= 1,
        "seed tracker announce",
    )
    .await;

    SeedProcess {
        child,
        magnet,
        info_hash,
    }
}

async fn run_output(args: &[String], timeout: Duration) -> std::process::Output {
    let future = Command::new(BIN).args(args).output();
    tokio::time::timeout(timeout, future)
        .await
        .expect("trrnt process timed out")
        .expect("run trrnt process")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seed_and_download_roundtrip_with_scripts() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("sample-dir")).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let out_dir = dir.path().join("out");
    let done_marker = dir.path().join("done.txt");
    let exit_marker = dir.path().join("exit.txt");
    let on_done = format!("echo done>{}", done_marker.display());
    let on_exit = format!("echo exit>{}", exit_marker.display());
    let blocklist = fixtures().join("torrents").join("blocklist.txt");

    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        "--quiet".to_owned(),
        "--out".to_owned(),
        out_dir.to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--blocklist".to_owned(),
        blocklist.to_string_lossy().into_owned(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
        "--on-done".to_owned(),
        on_done,
        "--on-exit".to_owned(),
        on_exit,
    ];
    let output = run_output(&args, Duration::from_secs(40)).await;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "download failed: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("trrnt is exiting..."),
        "missing exit notice: {stdout}"
    );

    let expected_root = out_dir.join("sample-dir");
    assert_eq!(
        fs::read_to_string(expected_root.join("a.txt")).expect("a.txt"),
        "alpha\n"
    );
    assert_eq!(
        fs::read_to_string(expected_root.join("b.txt")).expect("b.txt"),
        "beta beta\n"
    );
    assert_eq!(
        fs::read_to_string(expected_root.join("sub").join("c.txt")).expect("c.txt"),
        "gamma gamma gamma\n"
    );
    assert_eq!(
        fs::read(expected_root.join("empty.txt"))
            .expect("empty.txt")
            .len(),
        0
    );

    wait_until(
        Duration::from_secs(5),
        || done_marker.exists(),
        "--on-done script ran",
    )
    .await;
    wait_until(
        Duration::from_secs(5),
        || exit_marker.exists(),
        "--on-exit script ran",
    )
    .await;

    seed.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_select_list_and_index() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("select-dir")).await;
    let dir = tempfile::tempdir().expect("tempdir");

    // --select without an index lists the files and exits without downloading.
    let list_out = dir.path().join("list");
    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        "--select".to_owned(),
        "--quiet".to_owned(),
        "--out".to_owned(),
        list_out.to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = run_output(&args, Duration::from_secs(30)).await;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "list select failed: {stdout}");
    assert!(
        stdout.contains("Select a file to download:"),
        "missing listing header: {stdout}"
    );
    assert!(stdout.contains("a.txt"), "listing missing a.txt: {stdout}");
    assert!(stdout.contains("b.bin"), "listing missing b.bin: {stdout}");
    assert!(stdout.contains("c.txt"), "listing missing c.txt: {stdout}");
    assert!(
        stdout.contains("To select a specific file"),
        "missing re-run hint: {stdout}"
    );
    assert!(
        !has_written_data(&list_out),
        "listing mode must not download file data; found: {:?}\nstderr: {}",
        written_files(&list_out),
        String::from_utf8_lossy(&output.stderr)
    );

    // --select 0 downloads only the pieces owning a.txt (index 0, first piece),
    // not the 50 KB b.bin that spans the remaining pieces.
    let select_out = dir.path().join("selected");
    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        "--select".to_owned(),
        "0".to_owned(),
        "--quiet".to_owned(),
        "--out".to_owned(),
        select_out.to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = run_output(&args, Duration::from_secs(30)).await;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "select 0 failed: {:?} {stdout}",
        output.status.code()
    );
    let selected_root = select_out.join("select-dir");
    assert_eq!(
        fs::read(selected_root.join("a.txt")).expect("selected a.txt"),
        b"alpha\n".to_vec()
    );
    // librqbit preallocates files with their final length (zero-filled), so the
    // check is whether unselected files contain the real fixture bytes.
    let b_actual = fs::read(selected_root.join("b.bin")).expect("preallocated b.bin");
    let b_expected = fs::read(fixtures().join("select-dir").join("b.bin")).expect("fixture b.bin");
    assert_ne!(
        b_actual, b_expected,
        "unselected b.bin must not be fully downloaded"
    );
    let c_actual = fs::read(selected_root.join("c.txt")).expect("preallocated c.txt");
    assert_ne!(
        c_actual,
        b"omega\n".to_vec(),
        "unselected c.txt must not be downloaded"
    );

    // An out-of-range index fails with the JS CLI's message.
    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        "--select".to_owned(),
        "99".to_owned(),
        "--quiet".to_owned(),
        "--out".to_owned(),
        dir.path().join("bad").to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = run_output(&args, Duration::from_secs(30)).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("There's no file that maps to index 99"),
        "unexpected output: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    seed.stop().await;
}

fn has_written_data(dir: &Path) -> bool {
    !written_files(dir).is_empty()
}

fn written_files(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(written_files(&path));
        } else if let Ok(bytes) = fs::read(&path)
            && bytes.iter().any(|&byte| byte != 0)
        {
            found.push(format!("{} ({} bytes)", path.display(), bytes.len()));
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_stdout_pipes_the_largest_file() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("sample-dir")).await;
    let tmp = tempfile::Builder::new()
        .prefix("trrnt-test-cwd-")
        .tempdir()
        .expect("tempdir");

    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        "--stdout".to_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = {
        let future = Command::new(BIN)
            .args(&args)
            .current_dir(tmp.path())
            .output();
        tokio::time::timeout(Duration::from_secs(40), future)
            .await
            .expect("stdout download timed out")
            .expect("stdout download process")
    };
    assert!(
        output.status.success(),
        "stdout download failed: {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout,
        b"gamma gamma gamma\n".to_vec(),
        "stdout must contain exactly the largest file's bytes"
    );

    seed.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloadmeta_saves_a_torrent_file_from_a_magnet() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("sample-dir")).await;
    let dir = tempfile::tempdir().expect("tempdir");

    let args = vec![
        "downloadmeta".to_owned(),
        seed.magnet.clone(),
        "--quiet".to_owned(),
        "--out".to_owned(),
        dir.path().to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = run_output(&args, Duration::from_secs(40)).await;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "downloadmeta failed: {:?} {stdout}",
        output.status.code()
    );

    let torrent_path = dir.path().join(format!("{}.torrent", seed.info_hash));
    assert!(
        torrent_path.exists(),
        "missing saved torrent at {}",
        torrent_path.display()
    );
    let info = Command::new(BIN)
        .arg("info")
        .arg(&torrent_path)
        .output()
        .await
        .expect("run info");
    assert!(info.status.success(), "info on downloaded metadata failed");
    let info_text = String::from_utf8_lossy(&info.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&info_text).expect("info JSON");
    assert_eq!(parsed["infoHash"], seed.info_hash.as_str());
    assert_eq!(parsed["name"], "sample-dir");
    assert_eq!(parsed["files"].as_array().expect("files array").len(), 4);

    seed.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streaming_http_server_serves_full_ranges_and_headers() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("sample-dir")).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let http_port = free_port();
    let out_dir = dir.path().join("out");

    let mut downloader = Command::new(BIN)
        .arg("download")
        .arg(&seed.magnet)
        .arg("--quiet")
        .arg("--keep-seeding")
        .arg("--out")
        .arg(&out_dir)
        .arg("--port")
        .arg(http_port.to_string())
        .arg("--announce")
        .arg(tracker.announce_url())
        .arg("--torrent-port")
        .arg(free_port().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn downloader");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("http client");
    let hash = seed.info_hash.clone();
    let base = format!("http://127.0.0.1:{http_port}/webtorrent");

    // Wait for the embedded server to list the torrent.
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(response) = client.get(format!("{base}/{hash}")).send().await
            && response.status() == StatusCode::OK
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        ready,
        "streaming HTTP server did not come up on port {http_port}"
    );

    let page = client
        .get(format!("{base}/{hash}"))
        .send()
        .await
        .expect("torrent page")
        .text()
        .await
        .expect("page text");
    assert!(
        page.contains("c.txt"),
        "torrent page must list files: {page}"
    );
    assert!(
        page.contains("/webtorrent/"),
        "torrent page must link files: {page}"
    );

    // Try the path without and with the torrent-name prefix (librqbit stores
    // multi-file entries relative to the torrent root).
    let expected = b"gamma gamma gamma\n".to_vec();
    let mut file_url = None;
    for candidate in ["sub/c.txt", "sample-dir/sub/c.txt"] {
        let url = format!("{base}/{hash}/{candidate}");
        let response = client.get(&url).send().await.expect("file request");
        if response.status() == StatusCode::OK {
            let headers = response.headers().clone();
            let body = response.bytes().await.expect("file body").to_vec();
            assert_eq!(body, expected, "full file body mismatch for {candidate}");
            assert_eq!(
                headers.get("accept-ranges").and_then(|v| v.to_str().ok()),
                Some("bytes")
            );
            assert_eq!(
                headers
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some("*")
            );
            assert!(
                headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("text/plain")),
                "content-type: {:?}",
                headers.get("content-type")
            );
            assert_eq!(
                headers.get("content-length").and_then(|v| v.to_str().ok()),
                Some("18")
            );
            file_url = Some(url);
            break;
        }
    }
    let file_url = file_url.expect("file endpoint did not serve either candidate path");

    // Range request.
    let response = client
        .get(&file_url)
        .header("Range", "bytes=6-12")
        .send()
        .await
        .expect("range request");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 6-12/18")
    );
    let body = response.bytes().await.expect("range body");
    assert_eq!(&body[..], &expected[6..=12]);

    // Suffix range.
    let response = client
        .get(&file_url)
        .header("Range", "bytes=-5")
        .send()
        .await
        .expect("suffix range request");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let body = response.bytes().await.expect("suffix range body");
    assert_eq!(&body[..], &expected[13..]);

    // HEAD.
    let response = client.head(&file_url).send().await.expect("head request");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("18")
    );
    assert!(response.bytes().await.expect("head body").is_empty());

    // OPTIONS preflight.
    let response = client
        .request(reqwest::Method::OPTIONS, &file_url)
        .header("Access-Control-Request-Headers", "range")
        .send()
        .await
        .expect("options request");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-methods")
            .and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-headers")
            .and_then(|v| v.to_str().ok()),
        Some("range")
    );

    // Unknown file is a 404.
    let response = client
        .get(format!("{base}/{hash}/missing.txt"))
        .send()
        .await
        .expect("404 request");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let _ = downloader.kill().await;
    let _ = downloader.wait().await;
    seed.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_input_download_runs_quietly() {
    let tracker = TrackerServer::start().await;
    let seed = spawn_seed(&tracker, &fixtures().join("sample-dir")).await;
    let dir = tempfile::tempdir().expect("tempdir");

    // Re-downloading the same torrent id twice in one invocation is valid; both
    // share a session and the second resolves as already-managed.
    let args = vec![
        "download".to_owned(),
        seed.magnet.clone(),
        seed.magnet.clone(),
        "--out".to_owned(),
        dir.path().to_string_lossy().into_owned(),
        "--announce".to_owned(),
        tracker.announce_url(),
        "--torrent-port".to_owned(),
        free_port().to_string(),
    ];
    let output = run_output(&args, Duration::from_secs(40)).await;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "multi download failed: {stdout}");
    assert!(
        directory_has_files(&dir.path().join("sample-dir")),
        "multi download did not write files"
    );
    seed.stop().await;
}

fn directory_has_files(dir: &Path) -> bool {
    dir.join("a.txt").exists() && dir.join("sub").join("c.txt").exists()
}
