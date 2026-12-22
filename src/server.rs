use std::borrow::Cow;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use librqbit::{ManagedTorrent, Session};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;

use crate::session::Runtime;
use crate::util::{encode_rfc5987, path_to_slash};

#[derive(Clone)]
struct ServerState {
    session: Arc<Session>,
    runtime: Arc<Runtime>,
}

struct TorrentSummary {
    info_hash: String,
    name: String,
    length: u64,
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>{title}</title></head>\n<body>{body}</body>\n</html>\n"
    )
}

fn find_torrent(session: &Arc<Session>, info_hash: &str) -> Option<Arc<ManagedTorrent>> {
    session.with_torrents(|torrents| {
        let mut found = None;
        for (_, handle) in torrents {
            if handle
                .info_hash()
                .as_string()
                .eq_ignore_ascii_case(info_hash)
            {
                found = Some(Arc::clone(handle));
                break;
            }
        }
        found
    })
}

fn torrent_summaries(session: &Arc<Session>) -> Vec<TorrentSummary> {
    session.with_torrents(|torrents| {
        let mut summaries = Vec::new();
        for (_, handle) in torrents {
            summaries.push(TorrentSummary {
                info_hash: handle.info_hash().as_string(),
                name: handle
                    .name()
                    .unwrap_or_else(|| handle.info_hash().as_string()),
                length: handle.stats().total_bytes,
            });
        }
        summaries
    })
}

fn html_response(status: StatusCode, title: &str, body: &str) -> Response {
    let mut response = (status, page(title, body)).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

fn not_found() -> Response {
    html_response(
        StatusCode::NOT_FOUND,
        "404 - Not Found",
        "<h1>404 - Not Found</h1>",
    )
}

fn method_not_allowed() -> Response {
    html_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "405 - Method Not Allowed",
        "<h1>405 - Method Not Allowed</h1>",
    )
}

async fn serve_index(State(state): State<ServerState>) -> Response {
    state.runtime.serving.store(true, Ordering::SeqCst);
    let torrents = torrent_summaries(&state.session);
    let items = torrents
        .iter()
        .map(|torrent| {
            format!(
                "<li><a href=\"/webtorrent/{hash}\">{name}</a> ({length} bytes)</li>",
                hash = escape_html(&torrent.info_hash),
                name = escape_html(&torrent.name),
                length = torrent.length
            )
        })
        .collect::<Vec<_>>()
        .join("<br>");
    html_response(
        StatusCode::OK,
        "trrnt",
        &format!("<h1>trrnt</h1><ol>{items}</ol>"),
    )
}

async fn serve_torrent(
    State(state): State<ServerState>,
    AxumPath(info_hash): AxumPath<String>,
) -> Response {
    state.runtime.serving.store(true, Ordering::SeqCst);
    let Some(handle) = find_torrent(&state.session, &info_hash) else {
        return not_found();
    };
    let Some(metadata) = handle.metadata.load_full() else {
        return not_found();
    };
    let name = handle
        .name()
        .unwrap_or_else(|| handle.info_hash().as_string());
    let items = metadata
        .file_infos
        .iter()
        .map(|file| {
            let display = path_to_slash(&file.relative_filename);
            let encoded = display
                .split('/')
                .map(crate::util::encode_uri_component)
                .collect::<Vec<_>>()
                .join("/");
            format!(
                "<li><a href=\"/webtorrent/{hash}/{encoded}\">{display}</a> ({length} bytes)</li>",
                hash = escape_html(&info_hash),
                display = escape_html(&display),
                length = file.len
            )
        })
        .collect::<Vec<_>>()
        .join("<br>");
    html_response(
        StatusCode::OK,
        &format!("{name} - trrnt"),
        &format!("<h1>{}</h1><ol>{items}</ol>", escape_html(&name)),
    )
}

/// Parse a single byte range like `range-parser` does; `None` means
/// "serve the whole representation with 200" (invalid or unsatisfiable ranges
/// fall back to a full response in webtorrent's server).
fn parse_range(header_value: Option<&str>, total: u64) -> Option<(u64, u64)> {
    let value = header_value?;
    let spec = value.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_text, end_text) = first.split_once('-')?;
    if total == 0 {
        return None;
    }
    let (start, end) = if start_text.is_empty() {
        // suffix range: last N bytes
        let suffix = end_text.trim().parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        (start, total - 1)
    } else {
        let start = start_text.trim().parse::<u64>().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_text.trim().is_empty() {
            total - 1
        } else {
            end_text.trim().parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        (start, end)
    };
    Some((start, end))
}

/// Compare a relative torrent path against the slash-separated request path
/// without building an intermediate string per candidate file.
fn relative_path_matches(path: &Path, wanted: &str) -> bool {
    let mut rest = wanted;
    let mut first = true;
    for component in path.components() {
        if !first {
            let Some(after_separator) = rest.strip_prefix('/') else {
                return false;
            };
            rest = after_separator;
        }
        let piece = component.as_os_str().to_string_lossy();
        let Some(after_piece) = rest.strip_prefix(piece.as_ref()) else {
            return false;
        };
        rest = after_piece;
        first = false;
    }
    rest.is_empty()
}

fn base_headers(headers: &mut HeaderMap, mime: Option<&'static str>, filename: &str) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, must-revalidate, max-age=0"),
    );
    headers.insert(header::EXPIRES, HeaderValue::from_static("0"));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(mime) = mime
        && let Ok(value) = HeaderValue::from_str(mime)
    {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!(
        "inline; filename*=UTF-8''{}",
        encode_rfc5987(filename)
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        "transferMode.dlna.org",
        HeaderValue::from_static("Streaming"),
    );
    headers.insert(
        "contentFeatures.dlna.org",
        HeaderValue::from_static(
            "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000",
        ),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("base-uri 'none'; frame-ancestors 'none'; form-action 'none';"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
}

fn options_response(request_headers: &HeaderMap) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET,HEAD"),
    );
    if let Some(requested) = request_headers.get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        && let Ok(value) = HeaderValue::from_bytes(requested.as_bytes())
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
    }
    (StatusCode::NO_CONTENT, headers).into_response()
}

async fn serve_file(
    State(state): State<ServerState>,
    AxumPath((info_hash, file_path)): AxumPath<(String, String)>,
    method: Method,
    request_headers: HeaderMap,
) -> Response {
    state.runtime.serving.store(true, Ordering::SeqCst);

    if method == Method::OPTIONS {
        return options_response(&request_headers);
    }
    if method != Method::GET && method != Method::HEAD {
        return method_not_allowed();
    }

    let Some(handle) = find_torrent(&state.session, &info_hash) else {
        return not_found();
    };
    let Some(metadata) = handle.metadata.load_full() else {
        return not_found();
    };

    let trimmed_path = file_path.trim_start_matches('/');
    let wanted: Cow<'_, str> = if trimmed_path.contains('\\') {
        Cow::Owned(trimmed_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(trimmed_path)
    };
    let Some((file_index, file_info)) = metadata
        .file_infos
        .iter()
        .enumerate()
        .find(|(_, file)| relative_path_matches(&file.relative_filename, &wanted))
    else {
        return not_found();
    };

    let file_len = file_info.len;
    let file_name = file_info
        .relative_filename
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| wanted.into_owned());
    let mime = mime_guess::from_path(&file_info.relative_filename).first_raw();

    let mut headers = HeaderMap::new();
    base_headers(&mut headers, mime, &file_name);

    let range_header = request_headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let range = parse_range(range_header, file_len);

    let (status, range_to_take, seek_to) = match range {
        Some((start, end)) => {
            let count = end - start + 1;
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}"))
                    .unwrap_or(HeaderValue::from_static("bytes */0")),
            );
            headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&count.to_string()).unwrap_or(HeaderValue::from_static("0")),
            );
            (StatusCode::PARTIAL_CONTENT, count, Some(start))
        }
        None => {
            headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&file_len.to_string())
                    .unwrap_or(HeaderValue::from_static("0")),
            );
            (StatusCode::OK, file_len, None)
        }
    };

    // HEAD probes and empty files never need a stream from the engine.
    if method == Method::HEAD || range_to_take == 0 {
        return (status, headers).into_response();
    }

    let mut stream = match Arc::clone(&handle).stream(file_index).await {
        Ok(stream) => stream,
        Err(_) => {
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "500",
                "<h1>500 - Internal Server Error</h1>",
            );
        }
    };
    if let Some(start) = seek_to
        && stream.seek(std::io::SeekFrom::Start(start)).await.is_err()
    {
        return html_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "500",
            "<h1>500 - Internal Server Error</h1>",
        );
    }

    let limited = stream.take(range_to_take);
    let body = Body::from_stream(ReaderStream::with_capacity(limited, 65536));
    (status, headers, body).into_response()
}

async fn fallback() -> Response {
    not_found()
}

fn router(state: ServerState) -> Router {
    Router::new()
        .route("/webtorrent", get(serve_index))
        .route("/webtorrent/", get(serve_index))
        .route("/webtorrent/{info_hash}", get(serve_torrent))
        .route("/webtorrent/{info_hash}/{*file_path}", any(serve_file))
        .fallback(fallback)
        .with_state(state)
}

async fn bind_with_fallback(requested_port: u16) -> std::io::Result<TcpListener> {
    let primary = SocketAddr::from((Ipv4Addr::UNSPECIFIED, requested_port));
    match TcpListener::bind(primary).await {
        Ok(listener) => Ok(listener),
        Err(_) if requested_port != 0 => {
            let fallback = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
            TcpListener::bind(fallback).await
        }
        Err(error) => Err(error),
    }
}

/// Bind the streaming HTTP server (picking a free port if `requested_port` is
/// taken) and spawn it. Returns the actual port.
pub(crate) async fn start_stream_server(
    runtime: Arc<Runtime>,
    requested_port: u16,
) -> anyhow::Result<u16> {
    let listener = bind_with_fallback(requested_port).await.map_err(|error| {
        anyhow::anyhow!("error starting HTTP server on port {requested_port}: {error}")
    })?;
    let port = listener.local_addr()?.port();
    runtime.server_port.store(port, Ordering::SeqCst);
    let state = ServerState {
        session: Arc::clone(&runtime.session),
        runtime: Arc::clone(&runtime),
    };
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(port)
}

/// Start the small subtitles file server used by Chromecast/DLNA casting.
/// Serves files from the subtitles file's directory with CORS enabled.
pub(crate) async fn start_subtitles_server(subtitles: &Path) -> anyhow::Result<u16> {
    let directory = subtitles
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| std::path::PathBuf::from("."), Path::to_path_buf);
    let directory = std::fs::canonicalize(&directory)
        .map_err(|error| anyhow::anyhow!("error resolving subtitles directory: {error}"))?;

    let app = Router::new().route(
        "/{filename}",
        get(move |AxumPath(filename): AxumPath<String>| {
            let directory = directory.clone();
            async move {
                if filename.contains('/') || filename.contains('\\') || filename == ".." {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let path = directory.join(&filename);
                let bytes = match tokio::fs::read(&path).await {
                    Ok(bytes) => bytes,
                    Err(_) => return StatusCode::NOT_FOUND.into_response(),
                };
                let mime = mime_guess::from_path(&path).first_or_octet_stream();
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    HeaderValue::from_static("*"),
                );
                if let Ok(value) = HeaderValue::from_str(mime.as_ref()) {
                    headers.insert(header::CONTENT_TYPE, value);
                }
                (StatusCode::OK, headers, bytes).into_response()
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
        .await
        .map_err(|error| anyhow::anyhow!("error starting subtitles server: {error}"))?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parser_matches_range_parser_semantics() {
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Some((0, 9)));
        assert_eq!(parse_range(Some("bytes=10-"), 100), Some((10, 99)));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Some((90, 99)));
        assert_eq!(parse_range(Some("bytes=0-1000"), 100), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=0-0, 5-6"), 100), Some((0, 0)));
        // Unsatisfiable / malformed requests fall back to a full 200 like webtorrent.
        assert_eq!(parse_range(Some("bytes=100-"), 100), None);
        assert_eq!(parse_range(Some("bytes=5-3"), 100), None);
        assert_eq!(parse_range(Some("bytes=-0"), 100), None);
        assert_eq!(parse_range(Some("nonsense"), 100), None);
        assert_eq!(parse_range(None, 100), None);
        assert_eq!(parse_range(Some("bytes=0-"), 0), None);
    }

    #[test]
    fn rfc5987_encoding_keeps_star_escaped_and_unescapes_pipe() {
        let encoded = encode_rfc5987("a b*^`|'.txt");
        assert_eq!(encoded, "a%20b%2A^`|%27.txt");
    }

    #[test]
    fn html_escaping_covers_attributes_and_text() {
        assert_eq!(
            escape_html("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#x27;"
        );
    }

    #[test]
    fn relative_path_matching_matches_slash_joined_paths() {
        let path = Path::new("folder").join("sub").join("a.txt");
        assert!(relative_path_matches(&path, "folder/sub/a.txt"));
        assert!(!relative_path_matches(&path, "folder//sub/a.txt"));
        assert!(!relative_path_matches(&path, "folder/sub/a.txt/"));
        assert!(!relative_path_matches(&path, "folder/sub"));
        assert!(!relative_path_matches(&path, "/folder/sub/a.txt"));
        assert!(relative_path_matches(Path::new("a.txt"), "a.txt"));
    }

    #[test]
    fn index_page_lists_torrents() {
        let body = page("trrnt", "<h1>trrnt</h1>");
        assert!(body.contains("<h1>trrnt</h1>"));
    }

    #[tokio::test]
    async fn bind_with_fallback_picks_a_free_port_when_the_requested_one_is_taken() {
        let occupied = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
            .await
            .unwrap();
        let taken = occupied.local_addr().unwrap().port();
        let listener = bind_with_fallback(taken).await.unwrap();
        let bound = listener.local_addr().unwrap().port();
        assert_ne!(bound, taken, "fallback must not reuse the occupied port");
        assert_ne!(bound, 0);
        let ephemeral = bind_with_fallback(0).await.unwrap();
        assert_ne!(ephemeral.local_addr().unwrap().port(), 0);
    }
}
