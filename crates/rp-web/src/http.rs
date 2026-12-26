//! Signalling (plan 3.2): the player's static files, served from disk, and a WebSocket for
//! offer, answer and candidates. One router on two listeners: HTTPS with a self-signed
//! certificate made at start, and plain HTTP on loopback.

use crate::rtc::Signal;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};

pub struct App {
    pub token: String,
    pub player_dir: PathBuf,
    pub signals: mpsc::UnboundedSender<Signal>,
    pub next_peer: AtomicU64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum In {
    Offer {
        sdp: String,
    },
    Candidate {
        candidate: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Out<'a> {
    Answer { sdp: &'a str },
    Error { message: &'a str },
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/ws", get(ws))
        .route("/{*path}", get(file))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(axum::middleware::map_response(headers))
        .with_state(app)
}

async fn headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(HeaderName::from_static("cross-origin-opener-policy"), HeaderValue::from_static("same-origin"));
    h.insert(HeaderName::from_static("cross-origin-embedder-policy"), HeaderValue::from_static("require-corp"));
    res
}

/// `[A-Za-z0-9._-]+` and no `..`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains("..") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A player-relative path like `assets/index-AbC123.js`: at most 4 segments,
/// each a valid name and neither `.` nor `..`. The Vite build emits nested
/// assets, so single-segment serving is no longer enough.
pub fn valid_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 256 {
        return false;
    }
    let mut segments = 0;
    for seg in path.split('/') {
        segments += 1;
        if segments > 4 || seg == "." || !valid_name(seg) {
            return false;
        }
    }
    true
}

pub fn content_type(name: &str) -> &'static str {
    let file = name.rsplit('/').next().unwrap_or(name);
    match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

async fn index(State(app): State<Arc<App>>) -> Response {
    serve(&app, "index.html")
}

async fn file(State(app): State<Arc<App>>, Path(path): Path<String>) -> Response {
    if !valid_path(&path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve(&app, &path)
}

fn serve(app: &App, rel: &str) -> Response {
    // Player files are small: a blocking read is shorter than a hop to a blocking pool.
    // Segments were validated by valid_path, so joining one by one cannot escape.
    let mut full = app.player_dir.clone();
    for seg in rel.split('/') {
        full.push(seg);
    }
    match std::fs::read(&full) {
        Ok(bytes) => ([(CONTENT_TYPE, content_type(rel))], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn ws(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>, upgrade: WebSocketUpgrade) -> Response {
    if q.get("k") != Some(&app.token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade.on_upgrade(move |socket| peer_socket(app, socket))
}

async fn send(socket: &mut WebSocket, msg: &Out<'_>) -> bool {
    match serde_json::to_string(msg) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

/// One browser's signalling. The WebSocket lives as long as the peer: closing it drops the peer.
async fn peer_socket(app: Arc<App>, mut socket: WebSocket) {
    let peer = app.next_peer.fetch_add(1, Ordering::Relaxed);
    while let Some(Ok(msg)) = socket.recv().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        match serde_json::from_str::<In>(text.as_str()) {
            Ok(In::Offer { sdp }) => {
                let (reply, answer) = oneshot::channel();
                if app.signals.send(Signal::Offer { peer, sdp, reply }).is_err() {
                    break;
                }
                let ok = match answer.await {
                    Ok(Ok(sdp)) => send(&mut socket, &Out::Answer { sdp: &sdp }).await,
                    Ok(Err(e)) => send(&mut socket, &Out::Error { message: &e }).await,
                    Err(_) => false,
                };
                if !ok {
                    break;
                }
            }
            Ok(In::Candidate { candidate }) => {
                let _ = app.signals.send(Signal::Candidate { peer, candidate });
            }
            Err(e) => {
                if !send(&mut socket, &Out::Error { message: &format!("bad message: {e}") }).await {
                    break;
                }
            }
        }
    }
    let _ = app.signals.send(Signal::Closed { peer });
}

/// The self-signed certificate and key, PEM, for `localhost`, `127.0.0.1` and the LAN address.
pub fn self_signed(lan: Option<IpAddr>) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    if let Some(ip) = lan.filter(|ip| !ip.is_loopback()) {
        names.push(ip.to_string());
    }
    let ck = rcgen::generate_simple_self_signed(names).map_err(|e| format!("certificate: {e}"))?;
    Ok((ck.cert.pem().into_bytes(), ck.signing_key.serialize_pem().into_bytes()))
}

/// Binds both listeners (errors surface here, not later) and serves on them in the background.
pub async fn serve_all(app: Arc<App>, https: SocketAddr, http: Option<SocketAddr>, lan: Option<IpAddr>) -> Result<(), String> {
    let (cert, key) = self_signed(lan)?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(cert, key).await.map_err(|e| format!("tls config: {e}"))?;
    let router = router(app);
    let l = std::net::TcpListener::bind(https).map_err(|e| format!("bind {https}: {e}"))?;
    let server = axum_server::tls_rustls::from_tcp_rustls(l, tls).map_err(|e| format!("listen {https}: {e}"))?;
    let svc = router.clone().into_make_service();
    tokio::spawn(async move {
        if let Err(e) = server.serve(svc).await {
            eprintln!("rp-web: https server: {e}");
        }
    });
    if let Some(addr) = http {
        let l = std::net::TcpListener::bind(addr).map_err(|e| format!("bind {addr}: {e}"))?;
        let server = axum_server::from_tcp(l).map_err(|e| format!("listen {addr}: {e}"))?;
        let svc = router.into_make_service();
        tokio::spawn(async move {
            if let Err(e) = server.serve(svc).await {
                eprintln!("rp-web: http server: {e}");
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        for ok in ["index.html", "main.js", "a-b_c.1.mjs"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "..", "a..js", "sub/x.js", "x%2f.js", "~x", "a b"] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(content_type("main.js"), "text/javascript");
        assert_eq!(content_type("x.mjs"), "text/javascript");
        assert_eq!(content_type("assets/index-AbC123.js"), "text/javascript");
        assert_eq!(content_type("mod.wasm"), "application/wasm");
    }

    #[test]
    fn file_paths() {
        for ok in ["index.html", "assets/index-AbC123.js", "assets/worker-x_y.js", "a/b/c/d"] {
            assert!(valid_path(ok), "{ok}");
        }
        for bad in ["", "..", "../x", "a/../b", "a//b", "/abs", ".", "a/./b", "a b/c", "a/b/c/d/e"] {
            assert!(!valid_path(bad), "{bad}");
        }
    }

    #[test]
    fn signalling_json() {
        let o: In = serde_json::from_str(r#"{"type":"offer","sdp":"v=0"}"#).unwrap();
        assert!(matches!(o, In::Offer { sdp } if sdp == "v=0"));
        let c: In = serde_json::from_str(r#"{"type":"candidate","candidate":"candidate:1 1 udp 1 1.2.3.4 5 typ host","sdpMid":"0","sdpMLineIndex":0}"#).unwrap();
        assert!(matches!(c, In::Candidate { .. }));
        assert_eq!(serde_json::to_string(&Out::Answer { sdp: "x" }).unwrap(), r#"{"type":"answer","sdp":"x"}"#);
        assert_eq!(serde_json::to_string(&Out::Error { message: "m" }).unwrap(), r#"{"type":"error","message":"m"}"#);
    }
}
