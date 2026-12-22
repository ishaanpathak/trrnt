use std::path::PathBuf;

use clap::{Arg, ArgAction, ArgMatches, Command};

/// Which subcommand was requested. With no subcommand, `download` is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandKind {
    Download,
    DownloadMeta,
    Seed,
    Create,
    Info,
    Version,
    Help,
}

/// The `--select` / `-s` / `--interactive-select` selection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectChoice {
    /// No selection flag: keep the default (all files selected).
    NotSpecified,
    /// `--select` without a numeric index: list the files and exit.
    List,
    /// `--select <index>`: download only this file.
    Index(usize),
}

/// Parsed command-line arguments, mirroring webtorrent-cli's yargs shape.
#[derive(Debug, Clone)]
pub(crate) struct Cli {
    pub(crate) command: CommandKind,
    pub(crate) ids: Vec<String>,
    pub(crate) out: Option<PathBuf>,
    pub(crate) select: SelectChoice,
    pub(crate) interactive_select: bool,
    pub(crate) subtitles: Option<PathBuf>,
    pub(crate) port: u16,
    pub(crate) blocklist: Option<String>,
    pub(crate) announce: Option<String>,
    pub(crate) quiet: bool,
    pub(crate) download_limit_kbps: Option<f64>,
    pub(crate) upload_limit_kbps: Option<f64>,
    pub(crate) pip: bool,
    pub(crate) verbose: bool,
    pub(crate) playlist: bool,
    pub(crate) player_args: Option<String>,
    pub(crate) torrent_port: Option<u16>,
    pub(crate) dht_port: Option<u16>,
    pub(crate) not_on_top: bool,
    pub(crate) keep_seeding: bool,
    pub(crate) no_quit: bool,
    pub(crate) on_done: Option<String>,
    pub(crate) on_exit: Option<String>,
    pub(crate) airplay: bool,
    pub(crate) chromecast: Option<Vec<String>>,
    pub(crate) dlna: bool,
    pub(crate) mplayer: bool,
    pub(crate) mpv: bool,
    pub(crate) omx: Option<String>,
    pub(crate) vlc: bool,
    pub(crate) iina: bool,
    pub(crate) smplayer: bool,
    pub(crate) xbmc: bool,
    pub(crate) stdout: bool,
}

const STREAMING_KEYS: [&str; 11] = [
    "airplay",
    "chromecast",
    "dlna",
    "mplayer",
    "mpv",
    "omx",
    "vlc",
    "iina",
    "smplayer",
    "xbmc",
    "stdout",
];

impl Cli {
    /// Names of streaming options present on the command line, in option order.
    pub(crate) fn selected_streaming_options(&self) -> Vec<&'static str> {
        let flags = [
            ("airplay", self.airplay),
            ("chromecast", self.chromecast.is_some()),
            ("dlna", self.dlna),
            ("mplayer", self.mplayer),
            ("mpv", self.mpv),
            ("omx", self.omx.is_some()),
            ("vlc", self.vlc),
            ("iina", self.iina),
            ("smplayer", self.smplayer),
            ("xbmc", self.xbmc),
            ("stdout", self.stdout),
        ];
        flags
            .into_iter()
            .filter_map(|(name, enabled)| enabled.then_some(name))
            .collect()
    }

    /// The single selected streaming target, or `None` when zero or multiple
    /// streaming flags are present (webtorrent-cli's `playerName`).
    pub(crate) fn player_name(&self) -> Option<&'static str> {
        let selected = self.selected_streaming_options();
        if selected.len() == 1 {
            selected.first().copied()
        } else {
            None
        }
    }

    /// The value of a streaming flag used in the multi-input validation error.
    pub(crate) fn streaming_flag_is_set(&self, name: &str) -> bool {
        match name {
            "airplay" => self.airplay,
            "chromecast" => self.chromecast.is_some(),
            "dlna" => self.dlna,
            "mplayer" => self.mplayer,
            "mpv" => self.mpv,
            "omx" => self.omx.is_some(),
            "vlc" => self.vlc,
            "iina" => self.iina,
            "smplayer" => self.smplayer,
            "xbmc" => self.xbmc,
            "stdout" => self.stdout,
            "select" => self.select != SelectChoice::NotSpecified,
            "subtitles" => self.subtitles.is_some(),
            _ => false,
        }
    }

    pub(crate) fn select_flag_present(&self) -> bool {
        self.select != SelectChoice::NotSpecified || self.interactive_select
    }
}

const AFTER_HELP: &str = "\
Examples:
  trrnt download \"magnet:...\" --vlc
  trrnt \"magnet:...\" --vlc --player-args=\"--video-on-top --repeat\"

Default output location:
  * when streaming: Temp folder
  * when downloading: Current directory

Specify <torrent-id> as one of:
  * magnet uri
  * http url to .torrent file
  * filesystem path to .torrent file
  * info hash (hex string)";

fn global_arg(id: &'static str) -> Arg {
    Arg::new(id).global(true)
}

fn flag_arg(id: &'static str, long: &'static str, help: &'static str) -> Arg {
    global_arg(id)
        .long(long)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn value_arg(
    id: &'static str,
    long: &'static str,
    value_name: &'static str,
    help: &'static str,
) -> Arg {
    global_arg(id).long(long).value_name(value_name).help(help)
}

/// Clap command definition. Kept as a function so tests can snapshot help too.
pub(crate) fn build_command() -> Command {
    Command::new("trrnt")
        .bin_name("trrnt")
        .about("WebTorrent-compatible streaming torrent client for the command line")
        .after_help(AFTER_HELP)
        .disable_help_subcommand(true)
        .disable_version_flag(true)
        .subcommand_precedence_over_arg(true)
        .arg(
            Arg::new("torrent-ids")
                .value_name("torrent-id")
                .num_args(0..)
                .action(ArgAction::Append)
                .help("Torrent id: magnet uri, .torrent file/url, or info hash"),
        )
        .arg(flag_arg("version_flag", "version", "Show version information").short('v'))
        .arg(value_arg("out", "out", "path", "Set download destination").short('o'))
        .arg(
            global_arg("select")
                .long("select")
                .short('s')
                .value_name("index")
                .num_args(0..=1)
                .default_missing_value("")
                .help("Select specific file in torrent (omit index to list files)"),
        )
        .arg(
            flag_arg(
                "interactive_select",
                "interactive-select",
                "Interactively select specific file in torrent",
            )
            .short('i'),
        )
        .arg(value_arg("subtitles", "subtitles", "path", "Load subtitles file").short('t'))
        .arg(
            global_arg("port")
                .long("port")
                .short('p')
                .value_name("port")
                .value_parser(clap::value_parser!(u16))
                .default_value("8000")
                .help("Change the http server port"),
        )
        .arg(
            value_arg(
                "blocklist",
                "blocklist",
                "file/url",
                "Load blocklist file/url",
            )
            .short('b'),
        )
        .arg(value_arg("announce", "announce", "url", "Tracker URL to announce to").short('a'))
        .arg(flag_arg("quiet", "quiet", "Don't show UI on stdout").short('q'))
        .arg(
            value_arg(
                "download_limit",
                "download-limit",
                "number",
                "Maximum download speed in kB/s",
            )
            .short('d')
            .default_value("-1"),
        )
        .arg(
            value_arg(
                "upload_limit",
                "upload-limit",
                "number",
                "Maximum upload speed in kB/s",
            )
            .short('u')
            .default_value("-1"),
        )
        .arg(flag_arg(
            "pip",
            "pip",
            "Enter Picture-in-Picture if supported by the player",
        ))
        .arg(flag_arg(
            "verbose",
            "verbose",
            "Show torrent protocol details",
        ))
        .arg(flag_arg(
            "playlist",
            "playlist",
            "Open files in a playlist if supported by the player",
        ))
        .arg(
            value_arg(
                "player_args",
                "player-args",
                "args",
                "Add player specific arguments (see example)",
            )
            .allow_hyphen_values(true),
        )
        .arg(
            value_arg(
                "torrent_port",
                "torrent-port",
                "port",
                "Change the torrent seeding port",
            )
            .value_parser(clap::value_parser!(u16)),
        )
        .arg(
            value_arg("dht_port", "dht-port", "port", "Change the dht port")
                .value_parser(clap::value_parser!(u16)),
        )
        .arg(flag_arg(
            "not_on_top",
            "not-on-top",
            "Don't set \"always on top\" option in player",
        ))
        .arg(flag_arg(
            "keep_seeding",
            "keep-seeding",
            "Don't quit when done downloading",
        ))
        .arg(flag_arg(
            "no_quit",
            "no-quit",
            "Don't quit when player exits",
        ))
        .arg(value_arg(
            "on_done",
            "on-done",
            "script",
            "Run script after torrent download is done",
        ))
        .arg(value_arg(
            "on_exit",
            "on-exit",
            "script",
            "Run script before program exit",
        ))
        .arg(flag_arg("airplay", "airplay", "Apple TV"))
        .arg(
            global_arg("chromecast")
                .long("chromecast")
                .value_name("device")
                .num_args(0..=1)
                .action(ArgAction::Append)
                .default_missing_value("all")
                .help("Google Chromecast"),
        )
        .arg(flag_arg("dlna", "dlna", "DLNA"))
        .arg(flag_arg("mplayer", "mplayer", "MPlayer"))
        .arg(flag_arg("mpv", "mpv", "MPV"))
        .arg(
            global_arg("omx")
                .long("omx")
                .value_name("display")
                .num_args(0..=1)
                .default_missing_value("hdmi")
                .help("OMX"),
        )
        .arg(flag_arg("vlc", "vlc", "VLC"))
        .arg(flag_arg("iina", "iina", "IINA"))
        .arg(flag_arg("smplayer", "smplayer", "SMPlayer"))
        .arg(flag_arg("xbmc", "xbmc", "XBMC"))
        .arg(flag_arg(
            "stdout",
            "stdout",
            "Standard out (implies --quiet)",
        ))
        .subcommand(
            Command::new("download").about("Download a torrent").arg(
                Arg::new("torrent-ids")
                    .value_name("torrent-id")
                    .num_args(0..)
                    .action(ArgAction::Append),
            ),
        )
        .subcommand(
            Command::new("downloadmeta")
                .about("Download metadata of torrent")
                .arg(
                    Arg::new("torrent-ids")
                        .value_name("torrent-id")
                        .num_args(1..)
                        .required(true)
                        .action(ArgAction::Append),
                ),
        )
        .subcommand(
            Command::new("seed").about("Seed a file or a folder").arg(
                Arg::new("inputs")
                    .value_name("input")
                    .num_args(1..)
                    .required(true)
                    .action(ArgAction::Append),
            ),
        )
        .subcommand(
            Command::new("create")
                .about("Create a .torrent file")
                .arg(Arg::new("input").value_name("input").required(true)),
        )
        .subcommand(
            Command::new("info").about("Show torrent information").arg(
                Arg::new("torrent-id")
                    .value_name("torrent-id")
                    .required(true),
            ),
        )
        .subcommand(Command::new("version").about("Show version information"))
        .subcommand(Command::new("help").about("Show help information"))
}

fn ids_from(matches: &ArgMatches, id: &str) -> Vec<String> {
    matches
        .get_many::<String>(id)
        .map(|values| values.cloned().collect())
        .unwrap_or_default()
}

fn limit_from(matches: &ArgMatches, id: &str) -> Option<f64> {
    let raw = matches.get_one::<String>(id)?;
    let value = raw.parse::<f64>().ok()?;
    if value.is_finite() && value > 0.0 {
        Some(value)
    } else {
        None
    }
}

fn select_from(matches: &ArgMatches) -> SelectChoice {
    let Some(value) = matches.get_one::<String>("select") else {
        return SelectChoice::NotSpecified;
    };
    if value.is_empty() {
        return SelectChoice::List;
    }
    match value.parse::<usize>() {
        Ok(index) => SelectChoice::Index(index),
        // yargs leaves non-numeric `--select` values as strings, which the JS
        // CLI treats as the list-files arm (`typeof argv.select === 'number'`).
        Err(_) => SelectChoice::List,
    }
}

/// Parse process arguments. Help/version flags come back as `CommandKind`.
pub(crate) fn parse_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let matches = build_command().try_get_matches_from(args)?;
    Ok(cli_from_matches(&matches))
}

pub(crate) fn cli_from_matches(matches: &ArgMatches) -> Cli {
    let version_flag = matches.get_flag("version_flag");

    let (command, ids) = match matches.subcommand() {
        Some(("download", sub)) => (CommandKind::Download, ids_from(sub, "torrent-ids")),
        Some(("downloadmeta", sub)) => (CommandKind::DownloadMeta, ids_from(sub, "torrent-ids")),
        Some(("seed", sub)) => (CommandKind::Seed, ids_from(sub, "inputs")),
        Some(("create", sub)) => (
            CommandKind::Create,
            sub.get_one::<String>("input")
                .cloned()
                .into_iter()
                .collect(),
        ),
        Some(("info", sub)) => (
            CommandKind::Info,
            sub.get_one::<String>("torrent-id")
                .cloned()
                .into_iter()
                .collect(),
        ),
        Some(("version", _)) => (CommandKind::Version, Vec::new()),
        Some(("help", _)) => (CommandKind::Help, ids_from(matches, "torrent-ids")),
        _ => (CommandKind::Download, ids_from(matches, "torrent-ids")),
    };

    let mut effective_command = command;
    if version_flag
        && matches!(
            effective_command,
            CommandKind::Download | CommandKind::Version
        )
    {
        effective_command = CommandKind::Version;
    }

    let out = matches.get_one::<String>("out").map(PathBuf::from);
    let subtitles = matches.get_one::<String>("subtitles").map(PathBuf::from);
    let port = matches.get_one::<u16>("port").copied().unwrap_or(8000);
    let chromecast = matches
        .get_many::<String>("chromecast")
        .map(|values| values.cloned().collect::<Vec<_>>());

    Cli {
        command: effective_command,
        ids,
        out,
        select: select_from(matches),
        interactive_select: matches.get_flag("interactive_select"),
        subtitles,
        port,
        blocklist: matches.get_one::<String>("blocklist").cloned(),
        announce: matches.get_one::<String>("announce").cloned(),
        quiet: matches.get_flag("quiet"),
        download_limit_kbps: limit_from(matches, "download_limit"),
        upload_limit_kbps: limit_from(matches, "upload_limit"),
        pip: matches.get_flag("pip"),
        verbose: matches.get_flag("verbose"),
        playlist: matches.get_flag("playlist"),
        player_args: matches.get_one::<String>("player_args").cloned(),
        torrent_port: matches.get_one::<u16>("torrent_port").copied(),
        dht_port: matches.get_one::<u16>("dht_port").copied(),
        not_on_top: matches.get_flag("not_on_top"),
        keep_seeding: matches.get_flag("keep_seeding"),
        no_quit: matches.get_flag("no_quit"),
        on_done: matches.get_one::<String>("on_done").cloned(),
        on_exit: matches.get_one::<String>("on_exit").cloned(),
        airplay: matches.get_flag("airplay"),
        chromecast,
        dlna: matches.get_flag("dlna"),
        mplayer: matches.get_flag("mplayer"),
        mpv: matches.get_flag("mpv"),
        omx: matches.get_one::<String>("omx").cloned(),
        vlc: matches.get_flag("vlc"),
        iina: matches.get_flag("iina"),
        smplayer: matches.get_flag("smplayer"),
        xbmc: matches.get_flag("xbmc"),
        stdout: matches.get_flag("stdout"),
    }
}

/// Full help text (used by the `help` subcommand and the no-arguments case).
pub(crate) fn help_text() -> String {
    build_command().render_long_help().ansi().to_string()
}

/// Streaming option names in the multi-input validation order of the JS CLI.
pub(crate) fn invalid_multi_input_arguments(cli: &Cli) -> Option<&'static str> {
    const ORDER: [&str; 13] = [
        "airplay",
        "chromecast",
        "dlna",
        "mplayer",
        "mpv",
        "omx",
        "vlc",
        "iina",
        "xbmc",
        "stdout",
        "select",
        "subtitles",
        "smplayer",
    ];
    let _ = STREAMING_KEYS;
    ORDER
        .into_iter()
        .find(|name| cli.streaming_flag_is_set(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Cli {
        let mut all = vec!["trrnt"];
        all.extend_from_slice(args);
        parse_from(all).unwrap()
    }

    #[test]
    fn default_command_is_download() {
        let parsed = cli(&["magnet:?xt=urn:btih:abc", "--vlc"]);
        assert_eq!(parsed.command, CommandKind::Download);
        assert_eq!(parsed.ids, vec!["magnet:?xt=urn:btih:abc"]);
        assert!(parsed.vlc);
        assert_eq!(parsed.player_name(), Some("vlc"));
        assert_eq!(parsed.port, 8000);
    }

    #[test]
    fn subcommands_and_aliases_parse() {
        let parsed = cli(&[
            "download",
            "magnet:?a",
            "magnet:?b",
            "-o",
            "out",
            "-q",
            "-d",
            "12.5",
        ]);
        assert_eq!(parsed.command, CommandKind::Download);
        assert_eq!(parsed.ids.len(), 2);
        assert_eq!(parsed.out.as_deref(), Some(std::path::Path::new("out")));
        assert!(parsed.quiet);
        assert_eq!(parsed.download_limit_kbps, Some(12.5));

        let parsed = cli(&["info", "magnet:?a"]);
        assert_eq!(parsed.command, CommandKind::Info);
        assert_eq!(parsed.ids, vec!["magnet:?a"]);

        let parsed = cli(&["version"]);
        assert_eq!(parsed.command, CommandKind::Version);
        let parsed = cli(&["--version"]);
        assert_eq!(parsed.command, CommandKind::Version);
        let parsed = cli(&["-v"]);
        assert_eq!(parsed.command, CommandKind::Version);
        let parsed = cli(&["help"]);
        assert_eq!(parsed.command, CommandKind::Help);
    }

    #[test]
    fn select_modes() {
        assert_eq!(cli(&["magnet:?a"]).select, SelectChoice::NotSpecified);
        assert_eq!(cli(&["magnet:?a", "--select"]).select, SelectChoice::List);
        assert_eq!(
            cli(&["magnet:?a", "-s", "3"]).select,
            SelectChoice::Index(3)
        );
        assert_eq!(
            cli(&["magnet:?a", "--select", "abc"]).select,
            SelectChoice::List
        );
        assert!(cli(&["magnet:?a", "-i"]).interactive_select);
    }

    #[test]
    fn chromecast_and_omx_optional_values() {
        let parsed = cli(&["magnet:?a", "--chromecast"]);
        assert_eq!(parsed.chromecast, Some(vec!["all".to_owned()]));
        let parsed = cli(&["magnet:?a", "--chromecast", "Living Room TV"]);
        assert_eq!(parsed.chromecast, Some(vec!["Living Room TV".to_owned()]));
        let parsed = cli(&["magnet:?a", "--omx"]);
        assert_eq!(parsed.omx.as_deref(), Some("hdmi"));
        let parsed = cli(&["magnet:?a", "--omx", "pal"]);
        assert_eq!(parsed.omx.as_deref(), Some("pal"));
        assert!(cli(&["magnet:?a"]).chromecast.is_none());
        assert!(cli(&["magnet:?a"]).omx.is_none());
    }

    #[test]
    fn player_name_is_only_set_for_a_single_streaming_flag() {
        let parsed = cli(&["magnet:?a", "--vlc", "--mpv"]);
        assert_eq!(parsed.player_name(), None);
        let parsed = cli(&["magnet:?a", "--vlc"]);
        assert_eq!(parsed.player_name(), Some("vlc"));
        let parsed = cli(&["magnet:?a", "--stdout"]);
        assert_eq!(parsed.player_name(), Some("stdout"));
    }

    #[test]
    fn multi_input_invalid_argument_matches_js_order() {
        let parsed = cli(&["a", "b", "--mpv", "--vlc"]);
        assert_eq!(invalid_multi_input_arguments(&parsed), Some("mpv"));
        let parsed = cli(&["a", "b", "--subtitles", "x.srt"]);
        assert_eq!(invalid_multi_input_arguments(&parsed), Some("subtitles"));
        let parsed = cli(&["a", "b"]);
        assert_eq!(invalid_multi_input_arguments(&parsed), None);
    }

    #[test]
    fn help_mentions_usage() {
        let help = help_text();
        assert!(help.to_lowercase().contains("usage"));
        assert!(
            help.contains('\u{1b}'),
            "help text should carry ANSI styling"
        );
    }

    #[test]
    fn unknown_flag_is_an_error() {
        assert!(parse_from(["trrnt", "--definitely-not-a-flag"]).is_err());
    }
}
