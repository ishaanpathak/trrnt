use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// A minimal HTTP BitTorrent tracker used by the local-network tests. It keeps
/// peers in memory and replies to announces with BEP 23 compact peers.
pub(crate) struct TrackerServer {
    pub(crate) port: u16,
    state: Arc<TrackerState>,
    task: JoinHandle<()>,
}

type PeerAddress = (Ipv4Addr, u16);
type TrackerPeers = HashMap<Vec<u8>, Vec<PeerAddress>>;

#[derive(Default)]
struct TrackerState {
    peers: Mutex<TrackerPeers>,
}

impl TrackerServer {
    pub(crate) async fn start() -> Self {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind tracker");
        let port = listener.local_addr().expect("tracker addr").port();
        let state = Arc::new(TrackerState::default());
        let app = Router::new()
            .route("/announce", get(handle_announce))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { port, state, task }
    }

    pub(crate) fn announce_url(&self) -> String {
        format!("http://127.0.0.1:{}/announce", self.port)
    }

    pub(crate) fn peer_count_hex(&self, info_hash_hex: &str) -> usize {
        let bytes = hex_to_bytes(info_hash_hex);
        self.state
            .peers
            .lock()
            .expect("tracker state lock")
            .get(&bytes)
            .map_or(0, Vec::len)
    }
}

impl Drop for TrackerServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks(2)
        .filter_map(|pair| {
            if pair.len() == 2 {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|text| u8::from_str_radix(text, 16).ok())
            } else {
                None
            }
        })
        .collect()
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let pair = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = pair.and_then(|text| u8::from_str_radix(text, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

async fn handle_announce(
    State(state): State<Arc<TrackerState>>,
    RawQuery(query): RawQuery,
) -> (StatusCode, Vec<u8>) {
    let query = query.unwrap_or_default();
    let mut info_hash: Option<Vec<u8>> = None;
    let mut port: Option<u16> = None;
    let mut event: Option<String> = None;

    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "info_hash" => info_hash = Some(percent_decode_bytes(value)),
            "port" => port = value.parse::<u16>().ok(),
            "event" => event = Some(value.to_owned()),
            _ => {}
        }
    }

    let Some(info_hash) = info_hash else {
        return (StatusCode::BAD_REQUEST, b"missing info_hash".to_vec());
    };

    let peers = {
        let mut guard = state.peers.lock().expect("tracker state lock");
        let entry = guard.entry(info_hash.clone()).or_default();
        if event.as_deref() == Some("stopped") {
            if let Some(port) = port {
                entry.retain(|(_, existing)| *existing != port);
            }
        } else if let Some(port) = port
            && !entry.contains(&(Ipv4Addr::LOCALHOST, port))
        {
            entry.push((Ipv4Addr::LOCALHOST, port));
        }
        // Trackers do not hand an announcing peer its own address back.
        entry
            .iter()
            .copied()
            .filter(|(_, existing)| Some(*existing) != port)
            .collect::<Vec<_>>()
    };

    let mut compact = Vec::with_capacity(peers.len() * 6);
    for (ip, peer_port) in peers {
        compact.extend_from_slice(&ip.octets());
        compact.extend_from_slice(&peer_port.to_be_bytes());
    }

    let mut response = Vec::new();
    response.extend_from_slice(b"d8:intervali2e5:peers");
    response.extend_from_slice(compact.len().to_string().as_bytes());
    response.push(b':');
    response.extend_from_slice(&compact);
    response.extend_from_slice(b"e");
    (StatusCode::OK, response)
}

/// Pick an unused localhost port (bind then drop).
pub(crate) fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
    listener.local_addr().expect("addr").port()
}

/// Poll a condition until it holds or the timeout expires.
pub(crate) async fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if check() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
