use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_trrnt");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("run trrnt binary")
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context}: exit {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout_text(output),
        stderr_text(output)
    );
}

fn normalize_torrent_json(value: &mut Value) {
    if let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) {
        for file in files {
            if let Some(Value::String(path)) = file.get_mut("path") {
                *path = path.replace('\\', "/");
            }
        }
    }
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("invalid JSON: {error}\n{text}"))
}

#[test]
fn help_surfaces_exit_zero_and_show_usage() {
    for args in [vec!["help"], vec!["--help"], vec![]] {
        let output = run(&args);
        assert_success(&output, &format!("args: {args:?}"));
        let text = stdout_text(&output).to_lowercase();
        assert!(
            text.contains("usage"),
            "args {args:?} did not mention usage:\n{text}"
        );
    }
}

#[test]
fn version_surfaces_print_package_version() {
    let expected_prefix = env!("CARGO_PKG_VERSION");
    for args in [vec!["version"], vec!["--version"], vec!["-v"]] {
        let output = run(&args);
        assert_success(&output, &format!("args: {args:?}"));
        let text = stdout_text(&output);
        assert!(
            text.starts_with(expected_prefix),
            "args {args:?} printed {text:?}, expected prefix {expected_prefix:?}"
        );
        assert!(
            text.contains("librqbit"),
            "version line missing engine version: {text:?}"
        );
    }
}

#[test]
fn info_matches_recorded_parse_torrent_corpus() {
    let corpus = [
        ("leaves", "leaves.torrent"),
        ("alice", "alice.torrent"),
        ("folder", "folder.torrent"),
        ("numbers", "numbers.torrent"),
        ("lotsOfNumbers", "lots-of-numbers.torrent"),
        ("bunny", "bunny.torrent"),
        ("sintel", "sintel.torrent"),
        ("leavesMetadata", "leaves-metadata.torrent"),
    ];
    for (label, torrent_file) in corpus {
        let torrent_path = fixtures().join("torrents").join(torrent_file);
        let golden_path = fixtures()
            .join("golden")
            .join(format!("info_file_{label}.json"));
        let golden_text = fs::read_to_string(&golden_path).expect("golden info json");
        let mut expected = parse_json(&golden_text);
        normalize_torrent_json(&mut expected);

        let output = run(&["info", torrent_path.to_str().expect("utf8 path")]);
        assert_success(&output, &format!("info {label}"));
        let mut actual = parse_json(&stdout_text(&output));
        normalize_torrent_json(&mut actual);

        assert_eq!(actual, expected, "info parity mismatch for {label}");
    }
}

#[test]
fn info_magnet_and_hex_match_recorded_goldens() {
    let magnet = "magnet:?xt=urn:btih:d2474e86c95b19b8bcfdb92bc12c9d44667cfa36&dn=Leaves+of+Grass+by+Walt+Whitman.epub&tr=http%3A%2F%2Ftracker.example.com%2Fannounce&tr=http%3A%2F%2Ftracker.example2.com%2Fannounce&tr=udp%3A%2F%2Ftracker.example3.com%3A3310%2Fannounce&tr=udp%3A%2F%2Ftracker.example4.com%3A80&tr=udp%3A%2F%2Ftracker.example5.com%3A80&tr=udp%3A%2F%2Ftracker.example6.com%3A80";
    let golden_magnet = parse_json(
        &fs::read_to_string(fixtures().join("golden").join("info_leaves_magnet.json"))
            .expect("magnet golden"),
    );
    let output = run(&["info", magnet]);
    assert_success(&output, "info magnet");
    assert_eq!(parse_json(&stdout_text(&output)), golden_magnet);

    let golden_hex = parse_json(
        &fs::read_to_string(fixtures().join("golden").join("info_direct_hex.json"))
            .expect("hex golden"),
    );
    let output = run(&["info", "d2474e86c95b19b8bcfdb92bc12c9d44667cfa36"]);
    assert_success(&output, "info hex");
    assert_eq!(parse_json(&stdout_text(&output)), golden_hex);
}

#[test]
fn info_errors_and_out_file() {
    let corrupt = fixtures().join("torrents").join("corrupt.torrent");
    let output = run(&["info", corrupt.to_str().expect("utf8 path")]);
    assert!(!output.status.success(), "corrupt torrent must fail");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_text(&output).contains("Torrent is missing required field: info.name"),
        "unexpected error output: {}",
        stdout_text(&output)
    );

    let output = run(&["info", "/definitely/bad/path.torrent"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_text(&output).contains("Error"),
        "missing Error prefix: {}",
        stdout_text(&output)
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let out_path = dir.path().join("info.json");
    let leaves = fixtures().join("torrents").join("leaves.torrent");
    let output = run(&[
        "info",
        leaves.to_str().expect("utf8 path"),
        "--out",
        out_path.to_str().expect("utf8 path"),
    ]);
    assert_success(&output, "info --out");
    assert!(output.stdout.is_empty(), "--out must keep stdout empty");
    let written = parse_json(&fs::read_to_string(&out_path).expect("written info json"));
    let golden = parse_json(
        &fs::read_to_string(fixtures().join("golden").join("info_file_leaves.json"))
            .expect("leaves golden"),
    );
    assert_eq!(written["infoHash"], golden["infoHash"]);
    assert_eq!(written["pieces"], golden["pieces"]);
}

fn create_and_info(input: &Path) -> (Vec<u8>, Value) {
    let output = run(&["create", input.to_str().expect("utf8 path")]);
    assert_success(&output, "create");
    assert_eq!(
        output.stdout.first().copied(),
        Some(b'd'),
        "torrent must be bencoded"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let torrent_path = dir.path().join("created.torrent");
    fs::write(&torrent_path, &output.stdout).expect("write torrent");
    let info_output = run(&["info", torrent_path.to_str().expect("utf8 path")]);
    assert_success(&info_output, "info on created torrent");
    (output.stdout, parse_json(&stdout_text(&info_output)))
}

fn assert_create_matches_golden(input_rel: &str, golden_name: &str) {
    let input = fixtures().join(input_rel);
    let golden = parse_json(
        &fs::read_to_string(fixtures().join("golden").join(golden_name)).expect("create golden"),
    );
    let (_, mut actual) = create_and_info(&input);
    normalize_torrent_json(&mut actual);
    let mut expected = golden;
    normalize_torrent_json(&mut expected);

    for key in [
        "name",
        "announce",
        "infoHash",
        "urlList",
        "files",
        "length",
        "pieceLength",
        "lastPieceLength",
        "pieces",
    ] {
        assert_eq!(
            actual[&key], expected[&key],
            "create parity mismatch for field {key} on {input_rel}"
        );
    }
    assert_eq!(actual["createdBy"], "trrnt");
    assert!(
        actual["created"]
            .as_str()
            .is_some_and(|s| s.ends_with(".000Z")),
        "created must be an ISO timestamp: {}",
        actual["created"]
    );
}

#[test]
fn create_single_file_matches_create_torrent_golden() {
    assert_create_matches_golden("sample.bin", "create_sample_file.json");
}

#[test]
fn create_directory_matches_create_torrent_golden() {
    assert_create_matches_golden("sample-dir", "create_sample_dir.json");
}

#[test]
fn create_out_and_announce_flags() {
    let input = fixtures().join("sample.bin");
    let dir = tempfile::tempdir().expect("tempdir");
    let out_path = dir.path().join("sample.torrent");
    let output = run(&[
        "create",
        input.to_str().expect("utf8 path"),
        "--out",
        out_path.to_str().expect("utf8 path"),
    ]);
    assert_success(&output, "create --out");
    assert!(output.stdout.is_empty(), "--out must keep stdout empty");
    assert!(out_path.exists());
    let info = run(&["info", out_path.to_str().expect("utf8 path")]);
    assert_success(&info, "info on --out torrent");
    let parsed = parse_json(&stdout_text(&info));
    assert_eq!(
        parsed["infoHash"],
        "b4533bc25b4ab49acfc00f8d5ef21a1c9626502b"
    );

    let output = run(&[
        "create",
        input.to_str().expect("utf8 path"),
        "-a",
        "udp://tracker.example:1337/announce",
    ]);
    assert_success(&output, "create --announce");
    let dir = tempfile::tempdir().expect("tempdir");
    let torrent_path = dir.path().join("announced.torrent");
    fs::write(&torrent_path, &output.stdout).expect("write torrent");
    let info = run(&["info", torrent_path.to_str().expect("utf8 path")]);
    assert_success(&info, "info on announced torrent");
    let parsed = parse_json(&stdout_text(&info));
    assert_eq!(
        parsed["announce"],
        serde_json::json!(["udp://tracker.example:1337/announce"])
    );
    assert_eq!(
        parsed["infoHash"],
        "b4533bc25b4ab49acfc00f8d5ef21a1c9626502b"
    );
}

#[test]
fn create_missing_input_is_an_error() {
    let output = run(&["create", "/definitely/not/here.bin"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout_text(&output).contains("Error"));
}

#[test]
fn download_without_inputs_prints_help() {
    let output = run(&["download"]);
    assert_success(&output, "download with no ids");
    assert!(stdout_text(&output).to_lowercase().contains("usage"));
}

#[test]
fn multiple_inputs_reject_streaming_flags_in_js_order() {
    let output = run(&["download", "one", "two", "--vlc"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_text(&output)
            .contains("The --vlc argument cannot be used with multiple files/folders."),
        "unexpected output: {}",
        stdout_text(&output)
    );

    let output = run(&["download", "one", "two", "--mpv", "--vlc"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_text(&output)
            .contains("The --mpv argument cannot be used with multiple files/folders."),
        "unexpected output: {}",
        stdout_text(&output)
    );

    let output = run(&["download", "one", "two", "--subtitles", "subs.srt"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_text(&output)
            .contains("The --subtitles argument cannot be used with multiple files/folders."),
        "unexpected output: {}",
        stdout_text(&output)
    );
}

#[test]
fn download_invalid_torrent_is_an_error() {
    let output = run(&["download", "/definitely/not/a/torrent", "--quiet"]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout_text(&output);
    assert!(text.contains("Error"), "expected Error prefix, got: {text}");
}

#[test]
fn download_unknown_flag_is_a_clap_error() {
    let output = run(&[
        "download",
        "magnet:?xt=urn:btih:abc",
        "--definitely-not-a-flag",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout_text(&output);
    assert!(
        text.contains("Error") || text.to_lowercase().contains("error"),
        "got: {text}"
    );
}

#[test]
fn seed_with_torrent_path_delegates_to_download() {
    let output = run(&["seed", "/definitely/not/here.torrent", "--quiet"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout_text(&output).contains("Error"));
}

#[test]
fn help_strips_colors_when_piped_and_honors_force_color() {
    let help = run(&["help"]);
    assert_success(&help, "help (piped)");
    assert!(
        !help.stdout.contains(&0x1b),
        "piped help must not contain ANSI escapes"
    );

    let flag_help = run(&["--help"]);
    assert_success(&flag_help, "--help (piped)");
    assert!(
        !flag_help.stdout.contains(&0x1b),
        "piped --help must not contain ANSI escapes"
    );

    for args in [vec!["help"], vec!["--help"]] {
        let colored = Command::new(BIN)
            .args(&args)
            .env("CLICOLOR_FORCE", "1")
            .output()
            .expect("run colored help");
        assert_success(&colored, &format!("forced-color help {args:?}"));
        assert!(
            colored.stdout.contains(&0x1b),
            "forced-color help for {args:?} must contain ANSI escapes"
        );
    }
}
