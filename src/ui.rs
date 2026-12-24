use std::io::IsTerminal;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use crossterm::cursor::{Hide, Show};
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use librqbit::ManagedTorrent;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use tokio::task::JoinHandle;

use crate::session::{PeerCounts, Runtime, peer_counts, torrent_name};
use crate::style::{bold, green};
use crate::util::{humanize_seconds, prettier_bytes_u64, runtime_seconds, u64_to_f64};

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

/// The exact "torrent downloaded successfully ..." line, kept for parity.
pub(crate) fn download_success_line(peers: PeerCounts, start_time: SystemTime) -> String {
    let total = peers.total();
    let active = if total > 0 { total } else { 0 };
    format!(
        "torrent downloaded {} from {} {} in {}!",
        green("successfully"),
        bold(format!("{active}/{total}")),
        green("peers"),
        bold(format!("{}s", runtime_seconds(start_time)))
    )
}

/// Print the completion line directly (used when no interactive UI is active).
pub(crate) fn print_download_success(peers: PeerCounts, start_time: SystemTime) {
    anstream::println!("\n{}", download_success_line(peers, start_time));
}

/// Whether the TUI should emit color, honoring the same conventions as the
/// rest of the CLI (`NO_COLOR` and `CLICOLOR=0` disable it).
pub(crate) fn colors_enabled() -> bool {
    if std::env::var("NO_COLOR").is_ok_and(|value| !value.is_empty()) {
        return false;
    }
    if std::env::var("CLICOLOR").is_ok_and(|value| value == "0") {
        return false;
    }
    true
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "progress bar cell counts are bounded by the terminal width"
)]
fn filled_cells(ratio: f64, width: usize) -> usize {
    (ratio.clamp(0.0, 1.0) * width as f64).round() as usize
}

/// Owns the alternate-screen terminal until dropped, then restores it.
struct Tui {
    terminal: Terminal<CrosstermBackend<std::io::Stdout>>,
    active: bool,
}

impl Tui {
    fn new() -> Option<Self> {
        if !std::io::stdout().is_terminal() {
            return None;
        }
        let mut stdout = std::io::stdout();
        if crossterm::execute!(stdout, EnterAlternateScreen, Hide).is_err() {
            return None;
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Some(Self {
                terminal,
                active: true,
            }),
            Err(_) => {
                let mut stdout = std::io::stdout();
                let _ = crossterm::execute!(stdout, LeaveAlternateScreen, Show);
                None
            }
        }
    }

    fn restore(&mut self) {
        if self.active {
            let _ = crossterm::execute!(self.terminal.backend_mut(), LeaveAlternateScreen, Show);
            self.active = false;
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        self.restore();
    }
}

fn render(frame: &mut Frame<'_>, options: &UiOptions, use_color: bool) {
    let stats = options.torrent.handle.stats();
    let peers = peer_counts(&options.runtime.session);
    let seeding = stats.finished;
    let live = stats.live.as_ref();
    let down_speed = live.map_or(0, |live| live.download_speed.as_bytes());
    let up_speed = live.map_or(0, |live| live.upload_speed.as_bytes());
    let elapsed = runtime_seconds(options.start_time);
    let ratio = if stats.total_bytes == 0 {
        0.0
    } else {
        u64_to_f64(stats.progress_bytes) / u64_to_f64(stats.total_bytes)
    };

    let label = if use_color {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };
    let value = Style::default().add_modifier(Modifier::BOLD);
    let name = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let accent = if use_color {
        Style::default().fg(Color::Cyan)
    } else {
        value
    };
    let good = if use_color {
        Style::default().fg(Color::Green)
    } else {
        value
    };
    let warn = if use_color {
        Style::default().fg(Color::Yellow)
    } else {
        value
    };
    let state_style = if seeding { good } else { accent };
    let state = if seeding { "SEEDING" } else { "DOWNLOADING" };

    let title = Line::from(vec![
        Span::styled("trrnt", name),
        Span::styled(" · ", label),
        Span::styled(state, state_style),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(label)
        .title(title);
    let inner = block.inner(frame.area());
    frame.render_widget(block, frame.area());
    let padded = Rect::new(
        inner.x + 1,
        inner.y + 1,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(2),
    );

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(Span::styled(options.torrent.name.clone(), name)));
    if seeding {
        lines.push(Line::from(Span::styled(
            format!("magnet  {}", options.torrent.magnet_uri),
            label,
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!("hash    {}", options.torrent.info_hash),
            label,
        )));
    }
    lines.push(Line::from(""));

    let bar_width = usize::from(padded.width).saturating_sub(12);
    let filled = filled_cells(ratio, bar_width);
    let empty = bar_width.saturating_sub(filled);
    lines.push(Line::from(vec![
        Span::styled("█".repeat(filled), state_style),
        Span::styled("░".repeat(empty), label),
        Span::styled(format!("  {:.1}%", ratio * 100.0), value),
    ]));
    lines.push(Line::from(vec![
        Span::styled(
            format!(
                "{} / {}",
                prettier_bytes_u64(stats.progress_bytes),
                prettier_bytes_u64(stats.total_bytes)
            ),
            value,
        ),
        Span::styled("   ", label),
        Span::styled(format!("↓ {}/s", prettier_bytes_u64(down_speed)), good),
    ]));

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(format!("↓ {}/s", prettier_bytes_u64(down_speed)), good),
        Span::styled("   ", label),
        Span::styled(format!("↑ {}/s", prettier_bytes_u64(up_speed)), warn),
    ]));
    lines.push(Line::from(vec![
        Span::styled("peers ", label),
        Span::styled(peers.total().to_string(), value),
        Span::styled("   eta ", label),
        Span::styled(
            format_estimate(stats.progress_bytes, stats.total_bytes, down_speed),
            value,
        ),
        Span::styled("   elapsed ", label),
        Span::styled(format_runtime(elapsed), value),
    ]));
    lines.push(Line::from(vec![
        Span::styled("downloaded ", label),
        Span::styled(prettier_bytes_u64(stats.progress_bytes), value),
        Span::styled("   uploaded ", label),
        Span::styled(prettier_bytes_u64(stats.uploaded_bytes), value),
    ]));

    lines.push(Line::from(""));
    if let Some(player) = options.player_name {
        lines.push(Line::from(vec![
            Span::styled("streaming  ", label),
            Span::styled(player.to_owned(), value),
        ]));
    }
    if let Some(href) = &options.torrent.href {
        lines.push(Line::from(vec![
            Span::styled("server  ", label),
            Span::styled(href.clone(), accent),
        ]));
    }
    if let Some(out_display) = &options.torrent.out_display {
        lines.push(Line::from(vec![
            Span::styled("saving  ", label),
            Span::styled(out_display.clone(), value),
        ]));
    }
    if options.verbose {
        lines.push(Line::from(vec![
            Span::styled("queued ", label),
            Span::styled(peers.queued.to_string(), value),
            Span::styled("   blocked ", label),
            Span::styled(
                peers
                    .blocked_incoming
                    .saturating_add(peers.blocked_outgoing)
                    .to_string(),
                value,
            ),
        ]));
        let mut ports = Vec::new();
        if let Some(port) = options.torrent_port.filter(|&port| port != 0) {
            ports.push(format!("torrent port {port}"));
        }
        if let Some(port) = options.dht_port.filter(|&port| port != 0) {
            ports.push(format!("dht port {port}"));
        }
        if !ports.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("ports ", label),
                Span::styled(ports.join("   "), value),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("Ctrl-C to quit", label)));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), padded);
}

async fn run_tui(options: UiOptions) {
    let mut tui = match Tui::new() {
        Some(tui) => tui,
        None => return,
    };
    let use_color = colors_enabled();
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if options.runtime.exiting.load(Ordering::SeqCst)
            || options.runtime.cancellation.is_cancelled()
        {
            break;
        }
        if tui
            .terminal
            .draw(|frame| render(frame, &options, use_color))
            .is_err()
        {
            break;
        }
        tokio::select! {
            () = options.runtime.cancellation.cancelled() => break,
            _ = interval.tick() => {},
        }
    }
    tui.restore();
}

/// Spawn the status redraw loop as a ratatui alternate-screen interface.
pub(crate) fn spawn_ui(options: UiOptions) -> Option<JoinHandle<()>> {
    if options.quiet || !std::io::stdout().is_terminal() {
        return None;
    }
    Some(tokio::spawn(run_tui(options)))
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

    #[test]
    fn progress_bar_width_is_bounded() {
        assert_eq!(filled_cells(0.0, 40), 0);
        assert_eq!(filled_cells(1.0, 40), 40);
        assert_eq!(filled_cells(0.5, 40), 20);
        assert_eq!(filled_cells(2.0, 40), 40);
        assert_eq!(filled_cells(-1.0, 40), 0);
    }
}
