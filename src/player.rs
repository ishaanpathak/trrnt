use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use crate::cli::Cli;
use crate::session::Runtime;

/// Player argument tables, built once from the parsed CLI flags.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlayerArgs {
    pub(crate) vlc: Vec<String>,
    pub(crate) iina: Vec<String>,
    pub(crate) mpv: Vec<String>,
    pub(crate) mplayer: Vec<String>,
    pub(crate) smplayer: Vec<String>,
    pub(crate) omx: Vec<String>,
}

const IINA_CLI: &str = "/Applications/IINA.app/Contents/MacOS/iina-cli";

fn split_player_args(raw: &str) -> Vec<String> {
    // JS `str.split(' ')`, including empty strings for repeated spaces.
    raw.split(' ').map(str::to_owned).collect()
}

/// Build the player command lines the way webtorrent-cli's `init` does.
pub(crate) fn build_player_args(cli: &Cli, vlc_path: &str) -> PlayerArgs {
    let mut args = PlayerArgs {
        vlc: vec![
            vlc_path.to_owned(),
            "--play-and-exit".to_owned(),
            "--quiet".to_owned(),
        ],
        iina: vec![IINA_CLI.to_owned(), "--keep-running".to_owned()],
        mpv: vec![
            "mpv".to_owned(),
            "--really-quiet".to_owned(),
            "--loop=no".to_owned(),
        ],
        mplayer: vec![
            "mplayer".to_owned(),
            "-really-quiet".to_owned(),
            "-noidx".to_owned(),
            "-loop".to_owned(),
            "0".to_owned(),
        ],
        smplayer: vec!["smplayer".to_owned(), "-close-at-end".to_owned()],
        omx: vec![
            "lxterminal".to_owned(),
            "-e".to_owned(),
            "omxplayer".to_owned(),
            "-r".to_owned(),
            "--timeout".to_owned(),
            "60".to_owned(),
            "--no-ghost-box".to_owned(),
            "--align".to_owned(),
            "center".to_owned(),
            "-o".to_owned(),
            cli.omx.clone().unwrap_or_else(|| "hdmi".to_owned()),
        ],
    };

    if std::env::var_os("DEBUG").is_some() {
        args.vlc.extend([
            "--extraintf=http:logger".to_owned(),
            "--verbose=2".to_owned(),
            "--file-logging".to_owned(),
            "--logfile=vlc-log.txt".to_owned(),
        ]);
    }

    if let Some(subtitles) = &cli.subtitles {
        let text = subtitles.to_string_lossy().into_owned();
        args.vlc.push(format!("--sub-file={text}"));
        args.mplayer.push("-sub".to_owned());
        args.mplayer.push(text.clone());
        args.mpv.push(format!("--sub-file={text}"));
        args.omx.push("--subtitles".to_owned());
        args.omx.push(text.clone());
        args.smplayer.push("-sub".to_owned());
        args.smplayer.push(text);
    }

    if cli.pip {
        args.iina.push("--pip".to_owned());
    }

    if !cli.not_on_top {
        args.vlc.push("--video-on-top".to_owned());
        args.mplayer.push("-ontop".to_owned());
        args.mpv.push("--ontop".to_owned());
        args.smplayer.push("-ontop".to_owned());
    }

    if let Some(extra) = &cli.player_args
        && let Some(player) = cli.player_name()
    {
        let extra_args = split_player_args(extra);
        match player {
            "vlc" => args.vlc.extend(extra_args),
            "iina" => args.iina.extend(extra_args),
            "mpv" => args.mpv.extend(extra_args),
            "mplayer" => args.mplayer.extend(extra_args),
            "smplayer" => args.smplayer.extend(extra_args),
            "omx" => args.omx.extend(extra_args),
            _ => {}
        }
    }

    args
}

/// Locate an executable on PATH (with PATHEXT handling on Windows).
pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&paths) {
        for extension in &extensions {
            let file_name = if extension.is_empty() {
                name.to_owned()
            } else {
                format!("{name}{extension}")
            };
            let full = dir.join(&file_name);
            if full.is_file() {
                return Some(full);
            }
        }
        // On Unix executables have no extension; on Windows also try the bare name.
        let bare = dir.join(name);
        if bare.is_file() {
            return Some(bare);
        }
    }
    None
}

/// Find VLC the way `vlc-command` does: PATH first, then the usual install
/// locations per platform.
pub(crate) fn find_vlc() -> Option<String> {
    if let Some(found) = find_executable("vlc") {
        return Some(found.to_string_lossy().into_owned());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            candidates.push(
                PathBuf::from(program_files)
                    .join("VideoLAN")
                    .join("VLC")
                    .join("vlc.exe"),
            );
        }
        if let Some(program_files_x86) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(
                PathBuf::from(program_files_x86)
                    .join("VideoLAN")
                    .join("VLC")
                    .join("vlc.exe"),
            );
        }
    } else if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/Applications/VLC.app/Contents/MacOS/VLC"));
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
}

/// Spawn a player without a shell and request graceful exit when it quits
/// (unless `--no-quit`). Spawn failures come back as an error message.
pub(crate) fn spawn_player(
    program: &str,
    args: &[String],
    runtime: Arc<Runtime>,
    quit_on_exit: bool,
) -> Result<(), String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("error spawning {program}: {error}"))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
        if quit_on_exit {
            runtime.request_exit();
        }
    });
    Ok(())
}

/// Launch IINA through the `open` URL handler (macOS only), waiting for the
/// player to exit before requesting shutdown.
pub(crate) fn launch_iina(
    href: &str,
    runtime: Arc<Runtime>,
    quit_on_exit: bool,
) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("IINA is only supported on macOS".to_owned());
    }
    let url = format!("iina://weblink?url={href}");
    let program = "open";
    let args = vec!["-W".to_owned(), url];
    spawn_player(program, &args, runtime, quit_on_exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::parse_from;

    fn test_cli(extra: &[&str]) -> Cli {
        let mut args = vec!["trrnt", "magnet:?a"];
        args.extend_from_slice(extra);
        parse_from(args).unwrap()
    }

    #[test]
    fn default_args_match_webtorrent_cli() {
        let cli = test_cli(&[]);
        let args = build_player_args(&cli, "vlc");
        assert_eq!(args.vlc[0], "vlc");
        assert!(args.vlc.contains(&"--play-and-exit".to_owned()));
        assert!(args.vlc.contains(&"--video-on-top".to_owned()));
        assert!(args.mpv.contains(&"--ontop".to_owned()));
        assert!(args.omx.contains(&"hdmi".to_owned()));
        assert!(args.omx.contains(&"lxterminal".to_owned()));
    }

    #[test]
    fn option_modifiers_apply() {
        let cli = test_cli(&[
            "--not-on-top",
            "--subtitles",
            "subs.srt",
            "--mpv",
            "--player-args",
            "--cache=10 --speed=2",
        ]);
        let args = build_player_args(&cli, "vlc");
        assert!(!args.mpv.contains(&"--ontop".to_owned()));
        assert!(args.mpv.contains(&"--sub-file=subs.srt".to_owned()));
        assert!(args.mpv.contains(&"--cache=10".to_owned()));
        assert!(args.mpv.contains(&"--speed=2".to_owned()));
        // The subtitle flag goes to all subtitle-capable players.
        assert!(args.vlc.contains(&"--sub-file=subs.srt".to_owned()));
        assert!(args.mplayer.windows(2).any(|w| w == ["-sub", "subs.srt"]));
    }

    #[test]
    fn omx_display_and_pip() {
        let cli = test_cli(&["--omx", "pal", "--pip", "--iina"]);
        let args = build_player_args(&cli, "vlc");
        assert!(args.omx.contains(&"pal".to_owned()));
        assert!(args.iina.contains(&"--pip".to_owned()));
    }

    #[test]
    fn player_args_are_not_appended_for_cast_targets() {
        let cli = test_cli(&["--chromecast", "--player-args", "--ignored"]);
        let args = build_player_args(&cli, "vlc");
        assert!(!args.vlc.contains(&"--ignored".to_owned()));
    }
}
