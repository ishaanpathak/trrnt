use std::collections::HashSet;
use std::io::{BufWriter, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, Session};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

use crate::cast;
use crate::cli::{Cli, SelectChoice, help_text, invalid_multi_input_arguments};
use crate::create::{CreateOptions, create_torrent};
use crate::player;
use crate::server;
use crate::session::{EngineConfig, Runtime, create_session, download_add_options, peer_counts};
use crate::style::{blue, bold, bold_magenta, green, red, yellow};
use crate::torrent::{build_magnet_uri, info_json_for_identifier, normalize_torrent_id};
use crate::ui::{UiOptions, UiTorrent, download_success_line, print_download_success, spawn_ui};
use crate::util::{
    VERSION, encode_uri_component, network_address, path_to_slash, prettier_bytes_u64,
    spawn_shell_parts,
};

fn effective_quiet(cli: &Cli) -> bool {
    cli.quiet || cli.stdout || std::env::var_os("DEBUG").is_some()
}

/// Validate `--player`-only flags against multi-input invocations. Returns
/// whether the invocation has multiple inputs.
fn validate_multi_inputs(cli: &Cli, inputs: &[String]) -> Result<bool> {
    if inputs.len() > 1 {
        if let Some(argument) = invalid_multi_input_arguments(cli) {
            bail!("The --{argument} argument cannot be used with multiple files/folders.");
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

fn is_torrent_identifier(input: &str) -> bool {
    let extension = Path::new(input)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    extension.as_deref() == Some("torrent") || input.starts_with("magnet:")
}

fn split_script(script: &str) -> Vec<String> {
    script.split(' ').map(str::to_owned).collect()
}

fn engine_config(
    cli: &Cli,
    default_output_folder: std::path::PathBuf,
    announce: Option<String>,
) -> EngineConfig {
    EngineConfig {
        default_output_folder,
        blocklist: cli.blocklist.clone(),
        torrent_port: cli.torrent_port,
        dht_port: cli.dht_port,
        announce,
        download_limit_kbps: cli.download_limit_kbps,
        upload_limit_kbps: cli.upload_limit_kbps,
    }
}

/// Wait until a task (completion, player exit, Ctrl-C) requests shutdown.
pub(crate) async fn wait_for_exit(runtime: &Runtime) {
    loop {
        if runtime.exiting.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                runtime.exiting.store(true, Ordering::SeqCst);
                break;
            }
            () = runtime.exit_notify.notified() => {
                if runtime.exiting.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
    }
}

/// Run the `trrnt is exiting...` sequence: stop UI, run `--on-exit`, pause the
/// session so in-flight writes finish, and leave.
pub(crate) async fn graceful_exit(runtime: &Runtime, cli: &Cli, silent: bool) {
    runtime.exiting.store(true, Ordering::SeqCst);
    if !silent {
        anstream::println!("\n{}", green("trrnt is exiting..."));
    }
    runtime.cancellation.cancel();
    if let Some(on_exit) = &cli.on_exit {
        let _ = spawn_shell_parts(&split_script(on_exit));
    }
    runtime.session.stop().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// Stop the alternate-screen UI (if any) and restore the terminal before the
/// final plain-text lines are written.
async fn stop_ui(handle: &mut Option<JoinHandle<()>>, runtime: &Arc<Runtime>) {
    if let Some(handle) = handle.take() {
        runtime.cancellation.cancel();
        let _ = handle.await;
    }
}

struct FileEntry {
    path: String,
    name: String,
    len: u64,
}

fn file_entries(handle: &Arc<ManagedTorrent>) -> Result<Vec<FileEntry>> {
    let metadata = handle
        .metadata
        .load_full()
        .context("torrent metadata is not resolved")?;
    Ok(metadata
        .file_infos
        .iter()
        .map(|file| FileEntry {
            path: path_to_slash(&file.relative_filename),
            name: file
                .relative_filename
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path_to_slash(&file.relative_filename)),
            len: file.len,
        })
        .collect())
}

/// The reduce() default largest file index from the JS CLI: on equal lengths
/// the later file wins (`a.length > b.length ? a : b`).
fn largest_file_index(files: &[FileEntry]) -> Result<usize> {
    if files.is_empty() {
        bail!("There's no file that maps to index 0");
    }
    let mut best = 0usize;
    for index in 1..files.len() {
        if files[best].len <= files[index].len {
            best = index;
        }
    }
    Ok(best)
}

fn encode_file_href(base: &str, info_hash: &str, display_path: &str) -> String {
    let encoded = display_path
        .split('/')
        .map(encode_uri_component)
        .collect::<Vec<_>>()
        .join("/");
    format!("{base}/webtorrent/{info_hash}/{encoded}")
}

fn playlist_hrefs(
    base: &str,
    info_hash: &str,
    files: &[FileEntry],
    start_index: usize,
) -> Vec<String> {
    let mut hrefs: Vec<String> = files
        .iter()
        .map(|file| encode_file_href(base, info_hash, &file.path))
        .collect();
    if !hrefs.is_empty() {
        let len = hrefs.len();
        hrefs.rotate_left(start_index.min(len - 1));
    }
    hrefs
}

fn base_href_for(cli: &Cli, port: u16) -> String {
    let cast = cli.airplay || cli.chromecast.is_some() || cli.xbmc || cli.dlna;
    let host = if cast {
        network_address().unwrap_or_else(|| "localhost".to_owned())
    } else {
        "localhost".to_owned()
    };
    format!("http://{host}:{port}")
}

fn magnet_for_handle(handle: &Arc<ManagedTorrent>) -> String {
    let mut trackers: Vec<String> = handle
        .shared()
        .trackers
        .iter()
        .map(ToString::to_string)
        .collect();
    trackers.sort();
    build_magnet_uri(
        &handle.info_hash().as_string(),
        handle.name().as_deref(),
        &trackers,
        &[],
    )
}

fn prompt_interactive(files: &[FileEntry]) -> Result<usize> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("Could not render interactive selection mode in this terminal.");
    }
    let mut sorted: Vec<usize> = (0..files.len()).collect();
    sorted.sort_by(|&left, &right| {
        let l = files[left].path.to_lowercase();
        let r = files[right].path.to_lowercase();
        l.cmp(&r)
            .then_with(|| files[left].path.cmp(&files[right].path))
    });
    let labels: Vec<String> = sorted
        .iter()
        .map(|&index| {
            format!(
                "{} : {}",
                files[index].name,
                prettier_bytes_u64(files[index].len)
            )
        })
        .collect();
    let choices = labels.clone();
    let answer = inquire::Select::new("Choose one file", choices).prompt();
    match answer {
        Ok(choice) => {
            let position = labels
                .iter()
                .position(|label| label == &choice)
                .context("selected file disappeared")?;
            Ok(sorted[position])
        }
        Err(inquire::InquireError::NotTTY) => {
            bail!("Could not render interactive selection mode in this terminal.")
        }
        Err(error) => bail!("Could not start interactive selection mode: {error}"),
    }
}

fn print_file_listing(files: &[FileEntry]) {
    println!("Select a file to download:");
    for (index, file) in files.iter().enumerate() {
        anstream::println!(
            "{} {} {}",
            bold_magenta(format!("{index:<2}")),
            file.name,
            blue(format!("({})", prettier_bytes_u64(file.len)))
        );
    }
    println!("\nTo select a specific file, re-run `trrnt` with \"--select [index]\"");
    println!("Example: trrnt download \"magnet:...\" --select 0");
}

async fn add_download_torrent(
    session: &Arc<Session>,
    id: &str,
    cli: &Cli,
    quiet: bool,
) -> Result<Arc<ManagedTorrent>> {
    let normalized = normalize_torrent_id(id);
    let add = AddTorrent::from_cli_argument(&normalized)
        .with_context(|| format!("Invalid torrent identifier: {id}"))?;
    if !quiet {
        anstream::println!(
            "{} {} {}",
            green("fetching torrent metadata from"),
            bold(0),
            green("peers")
        );
    }
    let options = download_add_options(cli.select_flag_present());
    let response = session
        .add_torrent(add, Some(options))
        .await
        .with_context(|| format!("error adding torrent {id}"))?;
    let handle = response
        .into_handle()
        .context("error adding torrent to session")?;
    if !quiet {
        anstream::println!("{}", green("verifying existing torrent data..."));
    }
    handle
        .wait_until_initialized()
        .await
        .context("error initializing torrent")?;
    Ok(handle)
}

async fn spawn_casts(cli: &Cli, runtime: &Arc<Runtime>, href: &str, file_name: &str) -> Result<()> {
    let mut subtitles_url: Option<String> = None;
    if let Some(subtitles) = &cli.subtitles
        && (cli.chromecast.is_some() || cli.dlna)
    {
        let port = server::start_subtitles_server(subtitles).await?;
        let host = network_address().unwrap_or_else(|| "localhost".to_owned());
        let file_name = subtitles
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        subtitles_url = Some(format!(
            "http://{host}:{port}/{}",
            encode_uri_component(&file_name)
        ));
    }

    if cli.airplay {
        let href = href.to_owned();
        tokio::spawn(async move {
            if let Err(error) = cast::cast_airplay(&href).await {
                anstream::eprintln!("{} AirPlay: {error}", yellow("Warning:"));
            }
        });
    }

    if let Some(filter) = &cli.chromecast {
        let href = href.to_owned();
        let title = format!("WebTorrent - {file_name}");
        let filter = filter.clone();
        let subtitles = subtitles_url.clone();
        let runtime = Arc::clone(runtime);
        tokio::spawn(async move {
            if let Err(error) =
                cast::cast_chromecast(&runtime, &filter, &href, &title, subtitles.as_deref()).await
            {
                anstream::eprintln!("{} Chromecast: {error}", yellow("Warning:"));
            }
        });
    }

    if cli.xbmc {
        let href = href.to_owned();
        tokio::spawn(async move {
            if let Err(error) = cast::cast_xbmc(&href).await {
                anstream::eprintln!("{} XBMC: {error}", yellow("Warning:"));
            }
        });
    }

    if cli.dlna {
        let href = href.to_owned();
        let title = format!("WebTorrent - {file_name}");
        let mime = mime_guess::from_path(file_name)
            .first_raw()
            .map(str::to_owned);
        let subtitles = subtitles_url.clone();
        tokio::spawn(async move {
            if let Err(error) =
                cast::cast_dlna(&href, &title, mime.as_deref(), subtitles.as_deref()).await
            {
                anstream::eprintln!("{} DLNA: {error}", yellow("Warning:"));
            }
        });
    }
    Ok(())
}

fn spawn_local_player(
    cli: &Cli,
    runtime: &Arc<Runtime>,
    file_href: &str,
    playlist: &[String],
) -> Result<()> {
    let quit_on_exit = !cli.no_quit;
    let playlist_mode = cli.playlist && (cli.mpv || cli.mplayer || cli.vlc || cli.smplayer);
    let vlc_path = if cli.vlc {
        player::find_vlc()
            .ok_or_else(|| anyhow!("vlc not found — install VLC or put it on PATH"))?
    } else {
        String::new()
    };
    let args = player::build_player_args(cli, &vlc_path);
    let arguments_for = |player_args: &[String], program: &str| -> Result<()> {
        let mut extra = player_args[1..].to_vec();
        if playlist_mode {
            extra.extend(playlist.iter().cloned());
        } else {
            extra.push(file_href.to_owned());
        }
        player::spawn_player(program, &extra, Arc::clone(runtime), quit_on_exit)
            .map_err(|message| anyhow!(message))
    };

    if cli.vlc {
        let program = args.vlc[0].clone();
        arguments_for(&args.vlc, &program)?;
    } else if cli.iina {
        player::launch_iina(file_href, Arc::clone(runtime), quit_on_exit)
            .map_err(|message| anyhow!(message))?;
    } else if cli.mplayer {
        let program = args.mplayer[0].clone();
        arguments_for(&args.mplayer, &program)?;
    } else if cli.mpv {
        let program = args.mpv[0].clone();
        arguments_for(&args.mpv, &program)?;
    } else if cli.omx.is_some() {
        let program = args.omx[0].clone();
        arguments_for(&args.omx, &program)?;
    } else if cli.smplayer {
        let program = args.smplayer[0].clone();
        arguments_for(&args.smplayer, &program)?;
    }
    Ok(())
}

struct CompletionWatcher {
    start_time: SystemTime,
    player_name: Option<&'static str>,
    keep_seeding: bool,
    on_done: Option<String>,
    defer_success: bool,
}

fn spawn_completion_watcher(
    handle: Arc<ManagedTorrent>,
    runtime: Arc<Runtime>,
    quiet: bool,
    watcher: CompletionWatcher,
) {
    tokio::spawn(async move {
        if handle.wait_until_completed().await.is_err() {
            return;
        }
        let previous = runtime.remaining.fetch_sub(1, Ordering::SeqCst);
        let peers = peer_counts(&runtime.session);
        if !quiet {
            if watcher.defer_success {
                runtime.store_success_line(download_success_line(peers, watcher.start_time));
            } else {
                print_download_success(peers, watcher.start_time);
            }
        }
        if let Some(script) = watcher.on_done {
            let _ = spawn_shell_parts(&split_script(&script));
        }
        let serving = runtime.serving.load(Ordering::SeqCst);
        if watcher.player_name.is_none() && !serving && !watcher.keep_seeding && previous <= 1 {
            runtime.request_exit();
        }
    });
}

async fn spawn_stdout_stream(
    handle: Arc<ManagedTorrent>,
    runtime: Arc<Runtime>,
    index: usize,
    keep_seeding: bool,
) {
    tokio::spawn(async move {
        let mut stream = match Arc::clone(&handle).stream(index).await {
            Ok(stream) => stream,
            Err(error) => {
                anstream::eprintln!("{} {error:#}", red("Error:"));
                runtime.silent_exit.store(true, Ordering::SeqCst);
                runtime.request_exit();
                return;
            }
        };
        let mut stdout = tokio::io::stdout();
        let mut buffer = vec![0u8; 256 * 1024];
        let mut failed = false;
        loop {
            let read = match stream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => {
                    failed = true;
                    break;
                }
            };
            if stdout.write_all(&buffer[..read]).await.is_err() {
                failed = true;
                break;
            }
        }
        let _ = stdout.flush().await;
        if failed {
            runtime.silent_exit.store(true, Ordering::SeqCst);
            runtime.request_exit();
            return;
        }
        if !keep_seeding {
            runtime.silent_exit.store(true, Ordering::SeqCst);
            runtime.request_exit();
        }
    });
}

/// `trrnt download` / the default command.
pub(crate) async fn run_download(cli: Cli) -> Result<()> {
    if cli.ids.is_empty() {
        anstream::print!("{}", help_text());
        return Ok(());
    }

    let multi = validate_multi_inputs(&cli, &cli.ids)?;
    let quiet = effective_quiet(&cli) || multi;
    let start_time = SystemTime::now();
    let player_name = cli.player_name();

    let (output_folder, out_display, _temp_guard): (
        std::path::PathBuf,
        Option<String>,
        Option<TempDir>,
    ) = if let Some(out) = &cli.out {
        (out.clone(), Some(out.display().to_string()), None)
    } else if player_name.is_some() {
        let temp = tempfile::Builder::new()
            .prefix("trrnt-")
            .tempdir()
            .context("error creating temp folder")?;
        (temp.path().to_path_buf(), None, Some(temp))
    } else {
        let cwd = std::env::current_dir().context("error getting current directory")?;
        (cwd.clone(), Some(cwd.display().to_string()), None)
    };

    let config = engine_config(&cli, output_folder, cli.announce.clone());
    let session = create_session(&config).await?;
    let runtime = Arc::new(Runtime::new(Arc::clone(&session), cli.ids.len()));
    let port = server::start_stream_server(Arc::clone(&runtime), cli.port).await?;
    let base_href = base_href_for(&cli, port);

    let mut ui_handle = None;
    for id in &cli.ids {
        let handle = add_download_torrent(&session, id, &cli, quiet).await?;
        let files = file_entries(&handle)?;
        let info_hash = handle.info_hash().as_string();

        // `--select` without a numeric index lists the files and exits.
        if cli.select == SelectChoice::List {
            print_file_listing(&files);
            graceful_exit(&runtime, &cli, false).await;
            return Ok(());
        }

        let mut explicit_numeric_select: Option<usize> = match cli.select {
            SelectChoice::Index(index) => Some(index),
            _ => None,
        };

        if cli.interactive_select && files.len() > 1 {
            let files_for_prompt = files
                .iter()
                .map(|file| FileEntry {
                    path: file.path.clone(),
                    name: file.name.clone(),
                    len: file.len,
                })
                .collect::<Vec<_>>();
            let chosen = tokio::task::spawn_blocking(move || prompt_interactive(&files_for_prompt))
                .await
                .context("interactive selection task failed")??;
            explicit_numeric_select = Some(chosen);
        }

        let index = match explicit_numeric_select {
            Some(index) => {
                if index >= files.len() {
                    bail!("There's no file that maps to index {index}");
                }
                index
            }
            None => largest_file_index(&files)?,
        };

        if cli.select_flag_present() {
            let mut only_files = HashSet::new();
            only_files.insert(index);
            session
                .update_only_files(&handle, &only_files)
                .await
                .context("error selecting file")?;
            session
                .unpause(&handle)
                .await
                .context("error starting torrent after file selection")?;
        }

        let display_path = files[index].path.clone();
        let file_href = encode_file_href(&base_href, &info_hash, &display_path);
        let playlist_mode = cli.playlist && (cli.mpv || cli.mplayer || cli.vlc || cli.smplayer);
        let playlist_start = explicit_numeric_select.unwrap_or(0);
        let playlist = playlist_hrefs(&base_href, &info_hash, &files, playlist_start);
        let display_href = if playlist_mode {
            base_href.clone()
        } else {
            file_href.clone()
        };

        if cli.stdout {
            spawn_stdout_stream(
                Arc::clone(&handle),
                Arc::clone(&runtime),
                index,
                cli.keep_seeding,
            )
            .await;
        }

        spawn_local_player(&cli, &runtime, &file_href, &playlist)?;
        spawn_casts(&cli, &runtime, &display_href, &files[index].name).await?;

        let magnet = magnet_for_handle(&handle);
        let ui_options = UiOptions {
            runtime: Arc::clone(&runtime),
            torrent: UiTorrent::for_handle(
                Arc::clone(&handle),
                magnet,
                Some(display_href),
                out_display.clone(),
            ),
            quiet,
            verbose: cli.verbose,
            player_name,
            torrent_port: cli.torrent_port,
            dht_port: cli.dht_port,
            start_time,
        };
        let spawned_ui = spawn_ui(ui_options);
        let defer_success = spawned_ui.is_some();
        ui_handle = spawned_ui;

        spawn_completion_watcher(
            Arc::clone(&handle),
            Arc::clone(&runtime),
            quiet,
            CompletionWatcher {
                start_time,
                player_name,
                keep_seeding: cli.keep_seeding,
                on_done: cli.on_done.clone(),
                defer_success,
            },
        );
    }

    wait_for_exit(&runtime).await;
    stop_ui(&mut ui_handle, &runtime).await;
    if let Some(line) = runtime.take_success_line() {
        anstream::println!("\n{line}");
    }
    graceful_exit(&runtime, &cli, runtime.silent_exit.load(Ordering::SeqCst)).await;
    Ok(())
}

/// `trrnt downloadmeta` — fetch metadata only and save `<infoHash>.torrent`.
pub(crate) async fn run_download_meta(cli: Cli) -> Result<()> {
    if cli.ids.is_empty() {
        anstream::print!("{}", help_text());
        return Ok(());
    }
    let multi = validate_multi_inputs(&cli, &cli.ids)?;
    let quiet = effective_quiet(&cli) || multi;
    let stdout_mode = cli.stdout;
    let cwd = std::env::current_dir().context("error getting current directory")?;
    let out_dir: Option<std::path::PathBuf> = if let Some(out) = &cli.out {
        Some(out.clone())
    } else if stdout_mode {
        None
    } else {
        Some(cwd.clone())
    };
    let session_folder = out_dir.clone().unwrap_or_else(|| cwd.clone());
    let config = engine_config(&cli, session_folder, cli.announce.clone());
    let session = create_session(&config).await?;
    let runtime = Arc::new(Runtime::new(Arc::clone(&session), cli.ids.len()));

    for id in &cli.ids {
        let normalized = normalize_torrent_id(id);
        let add = AddTorrent::from_cli_argument(&normalized)
            .with_context(|| format!("Invalid torrent identifier: {id}"))?;
        if !quiet {
            anstream::println!(
                "{} {} {}",
                green("fetching torrent metadata from"),
                bold(0),
                green("peers")
            );
        }
        let options = AddTorrentOptions {
            list_only: true,
            overwrite: true,
            ..AddTorrentOptions::default()
        };
        let response = session
            .add_torrent(add, Some(options))
            .await
            .with_context(|| format!("error fetching metadata for {id}"))?;
        let AddTorrentResponse::ListOnly(list) = response else {
            bail!("unexpected response while fetching metadata for {id}");
        };
        let info_hash = list.info_hash.as_string();
        if stdout_mode {
            let mut stdout = std::io::stdout();
            stdout
                .write_all(&list.torrent_bytes)
                .context("error writing torrent data to stdout")?;
            let _ = stdout.flush();
        } else if let Some(dir) = &out_dir {
            let path = dir.join(format!("{info_hash}.torrent"));
            if !quiet {
                anstream::println!(
                    "{}",
                    green(format!(
                        "saving the .torrent file data to {} ...",
                        path.display()
                    ))
                );
            }
            std::fs::write(&path, &list.torrent_bytes)
                .with_context(|| format!("error writing {}", path.display()))?;
        }
    }

    graceful_exit(&runtime, &cli, stdout_mode).await;
    Ok(())
}

/// `trrnt seed` — create a torrent for each input and seed its existing files.
pub(crate) async fn run_seed(cli: Cli) -> Result<()> {
    if cli.ids.is_empty() {
        anstream::print!("{}", help_text());
        return Ok(());
    }
    if cli.ids.len() == 1 && is_torrent_identifier(&cli.ids[0]) {
        // The JS CLI delegates `seed <magnet|.torrent>` to the download command.
        return Box::pin(run_download(cli)).await;
    }

    let multi = validate_multi_inputs(&cli, &cli.ids)?;
    let quiet = effective_quiet(&cli) || multi;
    let start_time = SystemTime::now();
    let cwd = std::env::current_dir().context("error getting current directory")?;
    let config = engine_config(&cli, cwd, None);
    let session = create_session(&config).await?;
    let runtime = Arc::new(Runtime::new(Arc::clone(&session), cli.ids.len()));

    let mut ui_handle = None;
    for input in &cli.ids {
        let path = Path::new(input);
        let metadata =
            std::fs::metadata(path).with_context(|| format!("failed to stat {input}"))?;
        let created = create_torrent(
            path,
            &CreateOptions {
                announce: cli.announce.as_deref(),
                ..CreateOptions::default()
            },
        )
        .with_context(|| format!("error creating torrent for {input}"))?;
        let canonical =
            std::fs::canonicalize(path).with_context(|| format!("error resolving {input}"))?;
        let output_folder = if metadata.is_dir() {
            canonical
        } else {
            canonical
                .parent()
                .context("input file has no parent folder")?
                .to_path_buf()
        };
        let options = AddTorrentOptions {
            overwrite: true,
            output_folder: Some(output_folder.to_string_lossy().into_owned()),
            ..AddTorrentOptions::default()
        };
        let handle = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(Bytes::from(created.bytes)),
                Some(options),
            )
            .await
            .with_context(|| format!("error adding torrent for {input}"))?
            .into_handle()
            .context("error adding seeded torrent to session")?;
        handle
            .wait_until_initialized()
            .await
            .context("error initializing seeded torrent")?;
        let magnet_uri = build_magnet_uri(
            &created.info_hash,
            Some(&created.name),
            &created.trackers,
            &[],
        );
        if quiet {
            println!("{magnet_uri}");
        } else {
            let ui_options = UiOptions {
                runtime: Arc::clone(&runtime),
                torrent: UiTorrent::for_handle(Arc::clone(&handle), magnet_uri, None, None),
                quiet: false,
                verbose: cli.verbose,
                player_name: cli.player_name(),
                torrent_port: cli.torrent_port,
                dht_port: cli.dht_port,
                start_time,
            };
            ui_handle = spawn_ui(ui_options);
        }
    }

    wait_for_exit(&runtime).await;
    stop_ui(&mut ui_handle, &runtime).await;
    graceful_exit(&runtime, &cli, false).await;
    Ok(())
}

/// `trrnt create <input>` — write a `.torrent` file to stdout or `--out`.
pub(crate) fn run_create(cli: &Cli) -> Result<()> {
    let input = cli.ids.first().context("missing input path")?;
    let created = create_torrent(
        Path::new(input),
        &CreateOptions {
            announce: cli.announce.as_deref(),
            ..CreateOptions::default()
        },
    )?;
    if let Some(out) = &cli.out {
        std::fs::write(out, &created.bytes)
            .with_context(|| format!("error writing {}", out.display()))?;
    } else {
        let mut stdout = std::io::stdout();
        stdout
            .write_all(&created.bytes)
            .context("error writing torrent data to stdout")?;
        let _ = stdout.flush();
    }
    Ok(())
}

/// `trrnt info <torrent-id>` — print parse-torrent's JSON view.
pub(crate) fn run_info(cli: &Cli) -> Result<()> {
    let identifier = cli.ids.first().context("missing torrent-id")?;
    let json = info_json_for_identifier(identifier)?;
    if let Some(out) = &cli.out {
        let file = std::fs::File::create(out)
            .with_context(|| format!("error writing {}", out.display()))?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, &json)
            .with_context(|| format!("error writing {}", out.display()))?;
        writer
            .flush()
            .with_context(|| format!("error writing {}", out.display()))?;
    } else {
        let mut stdout = BufWriter::new(std::io::stdout().lock());
        serde_json::to_writer_pretty(&mut stdout, &json)
            .context("error writing torrent info to stdout")?;
        stdout
            .flush()
            .context("error writing torrent info to stdout")?;
    }
    Ok(())
}

pub(crate) fn run_version() {
    println!("{} (librqbit {})", VERSION, librqbit::version());
}

pub(crate) fn run_help() {
    anstream::print!("{}", help_text());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, len: u64) -> FileEntry {
        FileEntry {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            len,
        }
    }

    #[test]
    fn largest_file_index_ties_pick_the_later_file() {
        let files = vec![file("a", 5), file("b", 9), file("c", 9), file("d", 1)];
        assert_eq!(largest_file_index(&files).unwrap(), 2);
        assert_eq!(largest_file_index(&[file("only", 3)]).unwrap(), 0);
        assert!(largest_file_index(&[]).is_err());
    }

    #[test]
    fn file_hrefs_encode_each_segment_like_encode_uri_component() {
        assert_eq!(
            encode_file_href("http://localhost:8000", "abc", "My Folder/a b#1.txt"),
            "http://localhost:8000/webtorrent/abc/My%20Folder/a%20b%231.txt"
        );
    }

    #[test]
    fn playlist_rotation_starts_at_the_selected_index() {
        let files = vec![file("a.txt", 1), file("b.txt", 2), file("c.txt", 3)];
        let hrefs = playlist_hrefs("http://h", "hash", &files, 1);
        assert!(hrefs[0].ends_with("/b.txt"));
        assert!(hrefs[1].ends_with("/c.txt"));
        assert!(hrefs[2].ends_with("/a.txt"));
        let hrefs = playlist_hrefs("http://h", "hash", &files, 99);
        assert!(hrefs[0].ends_with("/c.txt"));
    }

    #[test]
    fn empty_file_list_errors_with_index_zero_message() {
        let error = largest_file_index(&[]).unwrap_err().to_string();
        assert!(error.contains("There's no file that maps to index 0"));
    }
}
