use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use librqbit::ManagedTorrent;
use tokio::task::JoinHandle;

use crate::session::{PeerCounts, Runtime, peer_counts, torrent_name};
use crate::style::{bold, green};
use crate::util::{humanize_seconds, prettier_bytes_u64, runtime_seconds};

/// Everything the progress UI needs for the (single) torrent on screen.
#[derive(Clone)]
pub(crate) struct UiTorrent {
    pub(crate) handle: Arc<ManagedTorrent>,
    pub(crate) name: String,
    pub(crate) info_hash: String,
    pub(crate) magnet_uri: String,
    /// Value shown after "Server running at:"; `None` for seed/info-less cases.
    pub(crate) href: Option<String>,
    /// Value shown after "Downloading to:"; `None` when streaming to memory/temp.
    pub(crate) out_display: Option<String>,
}

/// Display knobs derived from CLI flags.
#[derive(Clone)]
pub(crate) struct UiOptions {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) torrent: UiTorrent,
    pub(crate) quiet: bool,
    pub(crate) verbose: bool,
    pub(crate) player_name: Option<&'static str>,
    pub(crate) torrent_port: Option<u16>,
    pub(crate) dht_port: Option<u16>,
    pub(crate) start_time: SystemTime,
}

impl UiTorrent {
    pub(crate) fn for_handle(
        handle: Arc<ManagedTorrent>,
        magnet_uri: String,
        href: Option<String>,
        out_display: Option<String>,
    ) -> Self {
        let info_hash = handle.info_hash().as_string();
        let name = torrent_name(&handle);
        Self {
            handle,
            name,
            info_hash,
            magnet_uri,
            href,
            out_display,
        }
    }
}

pub(crate) fn format_runtime(seconds: u64) -> String {
    if seconds > 300 {
        humanize_seconds(f64::from(u32::try_from(seconds).unwrap_or(u32::MAX)))
    } else {
        format!("{seconds} seconds")
    }
}

pub(crate) fn format_estimate(progress_bytes: u64, total_bytes: u64, speed_bps: u64) -> String {
    if speed_bps == 0 || total_bytes <= progress_bytes {
        return "N/A".to_owned();
    }
    let remaining = total_bytes - progress_bytes;
    #[expect(
        clippy::as_conversions,
        reason = "remaining bytes and speed are below 2^53 for any practical transfer"
    )]
    let seconds = remaining as f64 / speed_bps as f64;
    humanize_seconds(seconds)
}

fn print_clear() {
    if std::io::stdout().is_terminal() {
        print!("\x1b[2J\x1b[H");
    }
}

/// Draw one frame of the torrent status screen.
pub(crate) fn draw_once(options: &UiOptions) {
    let runtime = &options.runtime;
    let torrent = &options.torrent;
    let stats = torrent.handle.stats();
    let peers = peer_counts(&runtime.session);
    let seeding = stats.finished;
    let download_speed = stats
        .live
        .as_ref()
        .map_or(0, |live| live.download_speed.as_bytes());
    let elapsed = runtime_seconds(options.start_time);

    print_clear();
    let mut out = anstream::stdout().lock();
    let state = if seeding { "Seeding:" } else { "Downloading:" };
    let _ = writeln!(out, "{} {}", green(state), bold(&torrent.name));
    if seeding {
        let _ = writeln!(out, "{} {}", green("Magnet:"), torrent.magnet_uri);
    } else {
        let _ = writeln!(out, "{} {}", green("Info hash:"), torrent.info_hash);
    }
    let mut port_info = Vec::new();
    if let Some(port) = options.torrent_port.filter(|&p| p != 0) {
        port_info.push(format!("{} {port}", green("Torrent port:")));
    }
    if let Some(port) = options.dht_port.filter(|&p| p != 0) {
        port_info.push(format!("{} {port}", green("DHT port:")));
    }
    if !port_info.is_empty() {
        let _ = writeln!(out, "{}", port_info.join(" "));
    }
    if let Some(player) = options.player_name {
        let _ = writeln!(
            out,
            "{} {}  {} {}",
            green("Streaming to:"),
            bold(player),
            green("Server running at:"),
            bold(torrent.href.as_deref().unwrap_or(""))
        );
    } else if let Some(href) = &torrent.href {
        let _ = writeln!(out, "{} {}", green("Server running at:"), bold(href));
    }
    if let Some(out_display) = &torrent.out_display {
        let _ = writeln!(out, "{} {}", green("Downloading to:"), bold(out_display));
    }
    let _ = writeln!(
        out,
        "{} {} {} {} {} {}",
        green("Speed:"),
        bold(format!("{}/s", prettier_bytes_u64(download_speed))),
        green("Downloaded:"),
        bold(format!(
            "{}/{}",
            prettier_bytes_u64(stats.progress_bytes),
            prettier_bytes_u64(stats.total_bytes)
        )),
        green("Uploaded:"),
        bold(prettier_bytes_u64(stats.uploaded_bytes))
    );
    let _ = writeln!(
        out,
        "{} {}  {} {}  {} {}",
        green("Running time:"),
        bold(format_runtime(elapsed)),
        green("Time remaining:"),
        bold(format_estimate(
            stats.progress_bytes,
            stats.total_bytes,
            download_speed
        )),
        green("Peers:"),
        bold(format!("{}/{}", peers.total(), peers.total()))
    );
    if options.verbose {
        let _ = writeln!(
            out,
            "{} {}  {} {}  {} {}",
            green("Queued peers:"),
            bold(peers.queued),
            green("Blocked peers:"),
            bold(
                peers
                    .blocked_incoming
                    .saturating_add(peers.blocked_outgoing)
            ),
            green("Hotswaps:"),
            bold(0)
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "{}", " ".repeat(60));
    if peers.total() > 0 {
        let _ = writeln!(out, "... and {} more", peers.total());
    }
    let _ = out.flush();
}

/// Spawn the 1-second status redraw loop, mirroring `drawTorrent`.
pub(crate) fn spawn_ui(options: UiOptions) -> Option<JoinHandle<()>> {
    if options.quiet {
        return None;
    }
    let runtime = Arc::clone(&options.runtime);
    Some(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip interval's immediate first tick; the JS loop waits a second too.
        interval.tick().await;
        loop {
            tokio::select! {
                () = runtime.cancellation.cancelled() => break,
                _ = interval.tick() => draw_once(&options),
            }
        }
    }))
}

/// The "torrent downloaded successfully ..." line printed once a torrent
/// finishes (same phrasing the original test asserts on).
pub(crate) fn print_download_success(peers: PeerCounts, start_time: SystemTime) {
    let total = peers.total();
    let active = if total > 0 { total } else { 0 };
    anstream::println!(
        "\ntorrent downloaded {} from {} {} in {}!",
        green("successfully"),
        bold(format!("{active}/{total}")),
        green("peers"),
        bold(format!("{}s", runtime_seconds(start_time)))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_display_switches_to_humanized_after_five_minutes() {
        assert_eq!(format_runtime(42), "42 seconds");
        assert_eq!(format_runtime(300), "300 seconds");
        assert_eq!(format_runtime(301), "5 minutes");
        assert_eq!(format_runtime(3600 * 2), "2 hours");
    }

    #[test]
    fn estimate_uses_speed_and_remaining() {
        assert_eq!(format_estimate(0, 0, 100), "N/A");
        assert_eq!(format_estimate(100, 100, 100), "N/A");
        assert_eq!(format_estimate(0, 1000, 0), "N/A");
        assert_eq!(format_estimate(0, 10_000_000, 5_000_000), "a few seconds");
        assert_eq!(format_estimate(0, 1_000_000_000, 100_000), "3 hours");
    }
}
