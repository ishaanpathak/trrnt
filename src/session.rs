use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrentOptions, DhtSessionConfig, ListenerOptions, ManagedTorrent, Session, SessionOptions,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::util::{VERSION, absolute_path, f64_to_u64};

/// Configuration derived from the CLI flags for one librqbit session.
#[derive(Debug, Clone)]
pub(crate) struct EngineConfig {
    pub(crate) default_output_folder: PathBuf,
    pub(crate) blocklist: Option<String>,
    pub(crate) torrent_port: Option<u16>,
    pub(crate) dht_port: Option<u16>,
    pub(crate) announce: Option<String>,
    pub(crate) download_limit_kbps: Option<f64>,
    pub(crate) upload_limit_kbps: Option<f64>,
}

/// Facts the progress UI and completion messages report.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PeerCounts {
    pub(crate) live: u32,
    pub(crate) queued: u32,
    pub(crate) blocked_incoming: u64,
    pub(crate) blocked_outgoing: u64,
}

impl PeerCounts {
    pub(crate) fn total(&self) -> u32 {
        self.live
    }
}

/// Numeric limit flag (kB/s) → librqbit's bytes/sec `NonZeroU32`.
fn limit_to_bps(kbps: Option<f64>) -> Option<NonZeroU32> {
    let kbps = kbps?;
    if !(kbps.is_finite() && kbps > 0.0) {
        return None;
    }
    let bytes = f64_to_u64(kbps * 1024.0).min(u64::from(u32::MAX));
    let value = u32::try_from(bytes).ok()?;
    NonZeroU32::new(value)
}

fn blocklist_url(blocklist: Option<&str>) -> Result<Option<String>> {
    let Some(text) = blocklist else {
        return Ok(None);
    };
    if text.starts_with("http://") || text.starts_with("https://") || text.starts_with("file://") {
        return Ok(Some(text.to_owned()));
    }
    let absolute = absolute_path(text);
    let url = match Url::from_file_path(&absolute) {
        Ok(url) => url,
        Err(()) => {
            return Err(anyhow::anyhow!(
                "cannot convert blocklist path to a file URL: {}",
                absolute.display()
            ));
        }
    };
    Ok(Some(url.to_string()))
}

/// Build the librqbit session used by `download`, `downloadmeta` and `seed`.
pub(crate) async fn create_session(config: &EngineConfig) -> Result<Arc<Session>> {
    let listen_addr = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        config.torrent_port.unwrap_or(0),
    );

    let mut trackers = HashSet::new();
    if let Some(announce) = &config.announce {
        let url =
            Url::parse(announce).with_context(|| format!("invalid tracker URL: {announce}"))?;
        trackers.insert(url);
    }

    let options = SessionOptions {
        dht: Some(DhtSessionConfig {
            bootstrap_addrs: None,
            port: config.dht_port,
            persistence: None,
        }),
        listen: Some(ListenerOptions {
            listen_addr,
            ..ListenerOptions::default()
        }),
        ratelimits: LimitsConfig {
            download_bps: limit_to_bps(config.download_limit_kbps),
            upload_bps: limit_to_bps(config.upload_limit_kbps),
        },
        blocklist_url: blocklist_url(config.blocklist.as_deref())?,
        trackers,
        client_name_and_version: Some(format!("trrnt {VERSION}")),
        ..SessionOptions::default()
    };

    Session::new_with_opts(config.default_output_folder.clone(), options)
        .await
        .context("error creating torrent session")
}

/// Default add options for a CLI download: overwrite existing files (needed to
/// resume and to verify pre-existing data), use the session output folder with
/// librqbit's automatic per-torrent subfolder.
///
/// Selection-mode downloads start paused so no piece is fetched before the
/// chosen file list is applied (`session.unpause` starts the transfer).
pub(crate) fn download_add_options(paused_for_selection: bool) -> AddTorrentOptions {
    AddTorrentOptions {
        paused: paused_for_selection,
        overwrite: true,
        ..AddTorrentOptions::default()
    }
}

/// Session-wide peer counters. The CLI runs one torrent per session except for
/// multi-download, where a single shared counter is the useful aggregate.
pub(crate) fn peer_counts(session: &Arc<Session>) -> PeerCounts {
    let snapshot = session.stats_snapshot();
    let live = snapshot
        .peers
        .live_tcp
        .saturating_add(snapshot.peers.live_utp)
        .saturating_add(snapshot.peers.live_socks);
    PeerCounts {
        live,
        queued: snapshot.peers.queued,
        blocked_incoming: snapshot.counters.blocked_incoming,
        blocked_outgoing: snapshot.counters.blocked_outgoing,
    }
}

/// The torrent name as shown in the UI.
pub(crate) fn torrent_name(handle: &Arc<ManagedTorrent>) -> String {
    handle
        .name()
        .unwrap_or_else(|| handle.info_hash().as_string())
}

/// Runtime objects shared by the tasks of a running command.
pub(crate) struct Runtime {
    pub(crate) session: Arc<Session>,
    pub(crate) cancellation: CancellationToken,
    pub(crate) exit_notify: Notify,
    pub(crate) exiting: std::sync::atomic::AtomicBool,
    pub(crate) silent_exit: std::sync::atomic::AtomicBool,
    pub(crate) serving: std::sync::atomic::AtomicBool,
    pub(crate) remaining: std::sync::atomic::AtomicUsize,
    pub(crate) server_port: std::sync::atomic::AtomicU16,
    /// Completion line held back until the alternate-screen UI is torn down.
    pub(crate) success_line: Mutex<Option<String>>,
}

impl Runtime {
    pub(crate) fn new(session: Arc<Session>, torrent_count: usize) -> Self {
        Self {
            session,
            cancellation: CancellationToken::new(),
            exit_notify: Notify::new(),
            exiting: std::sync::atomic::AtomicBool::new(false),
            silent_exit: std::sync::atomic::AtomicBool::new(false),
            serving: std::sync::atomic::AtomicBool::new(false),
            remaining: std::sync::atomic::AtomicUsize::new(torrent_count),
            server_port: std::sync::atomic::AtomicU16::new(0),
            success_line: Mutex::new(None),
        }
    }

    pub(crate) fn store_success_line(&self, line: String) {
        if let Ok(mut slot) = self.success_line.lock() {
            *slot = Some(line);
        }
    }

    pub(crate) fn take_success_line(&self) -> Option<String> {
        self.success_line
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    pub(crate) fn request_exit(&self) {
        if !self.exiting.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.exit_notify.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_conversion_matches_kb_to_bytes() {
        assert_eq!(limit_to_bps(None), None);
        assert_eq!(limit_to_bps(Some(-1.0)), None);
        assert_eq!(limit_to_bps(Some(0.0)), None);
        assert_eq!(limit_to_bps(Some(f64::NAN)), None);
        assert_eq!(limit_to_bps(Some(f64::INFINITY)), None);
        assert_eq!(limit_to_bps(Some(1.0)).map(NonZeroU32::get), Some(1024));
        assert_eq!(limit_to_bps(Some(1.5)).map(NonZeroU32::get), Some(1536));
        assert_eq!(
            limit_to_bps(Some(1e12)).map(NonZeroU32::get),
            Some(u32::MAX)
        );
    }
}
