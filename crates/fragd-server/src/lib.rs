//! FRAGD rendezvous and relay server.
//!
//! Responsibilities are deliberately small:
//! - authenticate device registrations (proof of possession of the identity key),
//! - route small signed signaling payloads between online devices,
//! - pair relay TCP streams by a random one-time token and copy bytes blindly.
//!
//! File data and signaling payload bodies are end-to-end encrypted or signed by
//! the clients. The relay never holds transfer keys or writes files.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use fragd_proto::{
    b64_decode, b64_encode, decode_relay_preamble, normalize_code, now_unix, random_bytes,
    verify_hello, ClientMessage, RelayRole, RelayToken, ServerMessage, SignalPayload,
    MAX_SIGNAL_BYTES, PROTOCOL_VERSION, RELAY_PREAMBLE_LEN,
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Minimum delay between two transfer requests from the same device.
const REQUEST_COOLDOWN: Duration = Duration::from_secs(5);
/// Upper bound for unpaired relay TCP streams waiting for a peer.
const MAX_PENDING_RELAY_STREAMS: usize = 4096;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub relay_bind: SocketAddr,
    /// Hostname or IP clients should use to reach the relay TCP port.
    /// When omitted, the host part of the WebSocket request is used.
    pub relay_public_host: Option<String>,
    /// Relay port advertised to clients. Defaults to the actual bound port.
    pub relay_public_port: Option<u16>,
    pub max_forward_per_minute: u32,
    /// Maximum number of simultaneously registered devices.
    pub max_clients: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787"
                .parse()
                .expect("valid default bind address"),
            relay_bind: "127.0.0.1:8788"
                .parse()
                .expect("valid default relay address"),
            relay_public_host: None,
            relay_public_port: None,
            max_forward_per_minute: 120,
            max_clients: 10_000,
        }
    }
}

pub struct RunningServer {
    pub ws_addr: SocketAddr,
    pub relay_addr: SocketAddr,
    pub relay_port: u16,
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    /// Stop accepting connections and abort server tasks. Connected clients
    /// notice the closed sockets and reconnect on their own.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown.send(true);
        for task in self.tasks.drain(..) {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

#[derive(Clone)]
struct AppState {
    config: Arc<ServerConfig>,
    clients: Arc<Mutex<HashMap<String, ClientEntry>>>,
    relay_tx: mpsc::UnboundedSender<RelayConn>,
    next_conn_id: Arc<AtomicU64>,
    relay_public_port: u16,
    request_times: Arc<Mutex<HashMap<String, Instant>>>,
}

struct ClientEntry {
    identity_pub: String,
    conn_id: u64,
    tx: mpsc::UnboundedSender<ServerMessage>,
}

struct RelayConn {
    token: RelayToken,
    role: RelayRole,
    stream: TcpStream,
}

pub async fn start(config: ServerConfig) -> Result<RunningServer, String> {
    let ws_listener = TcpListener::bind(config.bind)
        .await
        .map_err(|e| format!("cannot bind WebSocket listener on {}: {e}", config.bind))?;
    let relay_listener = TcpListener::bind(config.relay_bind)
        .await
        .map_err(|e| format!("cannot bind relay listener on {}: {e}", config.relay_bind))?;
    let ws_addr = ws_listener
        .local_addr()
        .map_err(|e| format!("cannot read WebSocket address: {e}"))?;
    let relay_addr = relay_listener
        .local_addr()
        .map_err(|e| format!("cannot read relay address: {e}"))?;
    let relay_port = config.relay_public_port.unwrap_or(relay_addr.port());
    let config = Arc::new(config);

    let (relay_tx, relay_rx) = mpsc::unbounded_channel::<RelayConn>();
    let (shutdown, shutdown_rx) = watch::channel(false);

    let state = AppState {
        config: config.clone(),
        clients: Arc::new(Mutex::new(HashMap::new())),
        relay_tx,
        next_conn_id: Arc::new(AtomicU64::new(1)),
        relay_public_port: relay_port,
        request_times: Arc::new(Mutex::new(HashMap::new())),
    };

    let mut tasks = Vec::new();

    // Relay coordinator: pair two TCP streams that present the same random token.
    {
        let mut shutdown_rx = shutdown_rx.clone();
        tasks.push(tokio::spawn(async move {
            relay_coordinator(relay_rx, &mut shutdown_rx).await;
        }));
    }

    // Relay TCP acceptor.
    {
        let relay_tx = state.relay_tx.clone();
        let mut shutdown_rx = shutdown_rx.clone();
        tasks.push(tokio::spawn(async move {
            relay_accept_loop(relay_listener, relay_tx, &mut shutdown_rx).await;
        }));
    }

    // HTTP + WebSocket signaling endpoint.
    {
        let app = Router::new()
            .route("/", get(ws_handler))
            .route("/ws", get(ws_handler))
            .route("/healthz", get(health))
            .with_state(state);
        let mut shutdown_rx = shutdown_rx.clone();
        tasks.push(tokio::spawn(async move {
            let server = axum::serve(ws_listener, app).with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            });
            let _ = server.await;
        }));
    }

    Ok(RunningServer {
        ws_addr,
        relay_addr,
        relay_port,
        shutdown,
        tasks,
    })
}

async fn health() -> impl IntoResponse {
    // The `fragd-relay` marker lets LAN clients recognize a FRAGD host during
    // subnet scanning when UDP broadcast discovery is filtered.
    (StatusCode::OK, "ok fragd-relay\n")
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    ws.max_message_size(MAX_SIGNAL_BYTES + 8 * 1024)
        .max_frame_size(MAX_SIGNAL_BYTES + 8 * 1024)
        .on_upgrade(move |socket| handle_socket(socket, state, host))
        .into_response()
}

fn host_without_port(host: &str) -> String {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_string();
        }
    }
    if let Some((name, port)) = host.rsplit_once(':') {
        if !name.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            return name.to_string();
        }
    }
    if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host.to_string()
    }
}

async fn send_message(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    message: &ServerMessage,
) -> Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|_| ())?;
    sender
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

async fn handle_socket(socket: WebSocket, state: AppState, host: Option<String>) {
    let (mut sender, mut receiver) = socket.split();
    let nonce: [u8; 32] = random_bytes();
    let challenge = ServerMessage::Challenge {
        nonce: b64_encode(&nonce),
    };
    if send_message(&mut sender, &challenge).await.is_err() {
        return;
    }

    // Registration must arrive promptly and prove possession of the identity key.
    let hello = timeout(Duration::from_secs(10), async {
        loop {
            match receiver.next().await {
                Some(Ok(Message::Text(text))) => {
                    return serde_json::from_str::<ClientMessage>(text.as_str()).ok();
                }
                Some(Ok(Message::Binary(bytes))) => {
                    return serde_json::from_slice::<ClientMessage>(&bytes).ok();
                }
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
            }
        }
    })
    .await;

    let hello = match hello {
        Ok(Some(ClientMessage::Hello {
            v,
            code,
            identity_pub,
            static_pub,
            sig,
        })) => (v, code, identity_pub, static_pub, sig),
        _ => {
            let error = ServerMessage::Error {
                code: "registration_failed".to_string(),
                message: "Expected a registration message.".to_string(),
                request_id: None,
            };
            let _ = send_message(&mut sender, &error).await;
            return;
        }
    };

    let (v, code, identity_pub, static_pub, sig) = hello;
    let code = match verify_hello(&nonce, v, &code, &identity_pub, &static_pub, &sig) {
        Ok(code) => code,
        Err(message) => {
            let error = ServerMessage::Error {
                code: "registration_failed".to_string(),
                message,
                request_id: None,
            };
            let _ = send_message(&mut sender, &error).await;
            return;
        }
    };

    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
    let relay_host = state
        .config
        .relay_public_host
        .clone()
        .unwrap_or_else(|| host_without_port(host.as_deref().unwrap_or("127.0.0.1")));
    let welcome = ServerMessage::Welcome {
        v: PROTOCOL_VERSION,
        code: code.clone(),
        relay_host,
        relay_port: state.relay_public_port,
        server_time: now_unix(),
    };

    // Queue Welcome before making this client reachable, so it is always the
    // first frame the client receives after registration.
    let registration_error: Option<(&'static str, &'static str)> = {
        let mut clients = match state.clients.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if clients.len() >= state.config.max_clients {
            Some((
                "server_full",
                "The relay is full right now. Try again in a moment.",
            ))
        } else if let Some(existing) = clients.get(&code) {
            Some(if existing.identity_pub == identity_pub {
                (
                    "already_connected",
                    "Another FRAGD instance is already connected with this device code. Close it and try again.",
                )
            } else {
                (
                    "code_collision",
                    "This device code is already registered by another identity. A new identity is required.",
                )
            })
        } else {
            if out_tx.send(welcome).is_err() {
                return;
            }
            clients.insert(
                code.clone(),
                ClientEntry {
                    identity_pub,
                    conn_id,
                    tx: out_tx.clone(),
                },
            );
            None
        }
    };
    if let Some((error_code, message)) = registration_error {
        let error = ServerMessage::Error {
            code: error_code.to_string(),
            message: message.to_string(),
            request_id: None,
        };
        let _ = send_message(&mut sender, &error).await;
        return;
    }

    let mut rate_window = Instant::now();
    let mut rate_count: u32 = 0;
    let mut last_seen = Instant::now();
    let mut idle_tick = tokio::time::interval(Duration::from_secs(15));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    idle_tick.tick().await;

    loop {
        tokio::select! {
            outbound = out_rx.recv() => {
                match outbound {
                    Some(message) => {
                        if send_message(&mut sender, &message).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_seen = Instant::now();
                        match serde_json::from_str::<ClientMessage>(text.as_str()) {
                            Ok(message) => {
                                if !handle_client_message(
                                    message,
                                    &code,
                                    &state,
                                    &out_tx,
                                    &mut rate_window,
                                    &mut rate_count,
                                ) {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = out_tx.send(ServerMessage::Error {
                                    code: "bad_message".to_string(),
                                    message: "Could not parse signaling message.".to_string(),
                                    request_id: None,
                                });
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        last_seen = Instant::now();
                        if let Ok(message) = serde_json::from_slice::<ClientMessage>(&bytes) {
                            if !handle_client_message(
                                message,
                                &code,
                                &state,
                                &out_tx,
                                &mut rate_window,
                                &mut rate_count,
                            ) {
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_seen = Instant::now();
                        if sender.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_seen = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                }
            }
            _ = idle_tick.tick() => {
                if last_seen.elapsed() > Duration::from_secs(55) {
                    break;
                }
            }
        }
    }

    if let Ok(mut clients) = state.clients.lock() {
        let remove = clients
            .get(&code)
            .map(|entry| entry.conn_id == conn_id)
            .unwrap_or(false);
        if remove {
            clients.remove(&code);
        }
    }
}

/// Returns false when the connection should be closed.
fn handle_client_message(
    message: ClientMessage,
    own_code: &str,
    state: &AppState,
    own_tx: &mpsc::UnboundedSender<ServerMessage>,
    rate_window: &mut Instant,
    rate_count: &mut u32,
) -> bool {
    match message {
        ClientMessage::Ping => {
            let _ = own_tx.send(ServerMessage::Pong);
            true
        }
        ClientMessage::Hello { .. } => {
            let _ = own_tx.send(ServerMessage::Error {
                code: "bad_message".to_string(),
                message: "This connection is already registered.".to_string(),
                request_id: None,
            });
            true
        }
        ClientMessage::Forward { to, payload } => {
            let request_id = payload.request_id().to_string();
            if rate_window.elapsed() >= Duration::from_secs(60) {
                *rate_window = Instant::now();
                *rate_count = 0;
            }
            *rate_count += 1;
            if *rate_count > state.config.max_forward_per_minute {
                let _ = own_tx.send(ServerMessage::Error {
                    code: "rate_limited".to_string(),
                    message: "Too many transfer requests. Slow down for a moment.".to_string(),
                    request_id: Some(request_id),
                });
                return true;
            }

            let normalized_to = match normalize_code(&to) {
                Ok(code) => code,
                Err(_) => {
                    let _ = own_tx.send(ServerMessage::Error {
                        code: "invalid_request".to_string(),
                        message: "Recipient device code is invalid.".to_string(),
                        request_id: Some(request_id),
                    });
                    return true;
                }
            };
            if normalized_to == own_code {
                let _ = own_tx.send(ServerMessage::Error {
                    code: "invalid_request".to_string(),
                    message: "Cannot forward a signal to the same device.".to_string(),
                    request_id: Some(request_id),
                });
                return true;
            }
            match serde_json::to_vec(&payload) {
                Ok(bytes) if bytes.len() > MAX_SIGNAL_BYTES => {
                    let _ = own_tx.send(ServerMessage::Error {
                        code: "too_large".to_string(),
                        message: "Signaling payload is too large.".to_string(),
                        request_id: Some(request_id),
                    });
                    return true;
                }
                Err(_) => return true,
                _ => {}
            }

            // Validate transfer request envelopes before routing. Recipients
            // verify them again; this just keeps obvious garbage off the wire.
            if let SignalPayload::Request { envelope } = &payload {
                let now = now_unix();
                let problem = match envelope.verify() {
                    Err(_) => Some("Transfer request signature is invalid.".to_string()),
                    Ok(()) if envelope.body.from != own_code => {
                        Some("Transfer request sender does not match this connection.".to_string())
                    }
                    Ok(()) if envelope.body.to != normalized_to => Some(
                        "Transfer request recipient does not match its destination.".to_string(),
                    ),
                    Ok(()) if !envelope.is_fresh(now) => {
                        Some("Transfer request has expired.".to_string())
                    }
                    Ok(()) => None,
                };
                if let Some(message) = problem {
                    let _ = own_tx.send(ServerMessage::Error {
                        code: "invalid_request".to_string(),
                        message,
                        request_id: Some(request_id),
                    });
                    return true;
                }

                // One transfer request per device every five seconds. This is
                // keyed by the authenticated code, so reconnecting or opening a
                // second socket does not reset the limit.
                let now = Instant::now();
                let allowed = match state.request_times.lock() {
                    Ok(mut times) => {
                        if times.len() > 4096 {
                            times.retain(|_, last| {
                                now.duration_since(*last) < Duration::from_secs(60)
                            });
                        }
                        match times.get(own_code) {
                            Some(last) if now.duration_since(*last) < REQUEST_COOLDOWN => false,
                            _ => {
                                times.insert(own_code.to_string(), now);
                                true
                            }
                        }
                    }
                    Err(_) => false,
                };
                if !allowed {
                    let _ = own_tx.send(ServerMessage::Error {
                        code: "rate_limited".to_string(),
                        message: "Please wait a few seconds before sending another request."
                            .to_string(),
                        request_id: Some(request_id),
                    });
                    return true;
                }
            }

            let target = state
                .clients
                .lock()
                .ok()
                .and_then(|clients| clients.get(&normalized_to).map(|entry| entry.tx.clone()));
            match target {
                Some(tx) => {
                    if tx
                        .send(ServerMessage::Forward {
                            from: own_code.to_string(),
                            payload,
                        })
                        .is_err()
                    {
                        let _ = own_tx.send(ServerMessage::Error {
                            code: "offline".to_string(),
                            message: format!("Device {normalized_to} is not online."),
                            request_id: Some(request_id),
                        });
                    }
                }
                None => {
                    let _ = own_tx.send(ServerMessage::Error {
                        code: "offline".to_string(),
                        message: format!("Device {normalized_to} is not online."),
                        request_id: Some(request_id),
                    });
                }
            }
            true
        }
    }
}

async fn relay_coordinator(
    mut rx: mpsc::UnboundedReceiver<RelayConn>,
    shutdown: &mut watch::Receiver<bool>,
) {
    let mut pending: HashMap<(RelayToken, u8), (TcpStream, Instant)> = HashMap::new();
    let mut cleanup = tokio::time::interval(Duration::from_secs(10));
    cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    cleanup.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = cleanup.tick() => {
                pending.retain(|_, (_, created)| created.elapsed() < Duration::from_secs(90));
            }
            incoming = rx.recv() => {
                let Some(conn) = incoming else { break };
                let opposite_key = (conn.token, conn.role.opposite() as u8);
                if let Some((peer, _)) = pending.remove(&opposite_key) {
                    tokio::spawn(async move {
                        let mut a = peer;
                        let mut b = conn.stream;
                        let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
                    });
                } else {
                    if pending.len() >= MAX_PENDING_RELAY_STREAMS {
                        pending.retain(|_, (_, created)| {
                            created.elapsed() < Duration::from_secs(90)
                        });
                        if pending.len() >= MAX_PENDING_RELAY_STREAMS {
                            continue; // Drop the new stream; pending map is full.
                        }
                    }
                    let key = (conn.token, conn.role as u8);
                    pending.insert(key, (conn.stream, Instant::now()));
                }
            }
        }
    }
}

async fn relay_accept_loop(
    listener: TcpListener,
    coordinator: mpsc::UnboundedSender<RelayConn>,
    shutdown: &mut watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((mut stream, _peer)) => {
                        let coordinator = coordinator.clone();
                        tokio::spawn(async move {
                            let mut preamble = [0u8; RELAY_PREAMBLE_LEN];
                            let read = timeout(Duration::from_secs(5), stream.read_exact(&mut preamble)).await;
                            if !matches!(read, Ok(Ok(_))) {
                                return;
                            }
                            let Ok((role, token)) = decode_relay_preamble(&preamble) else {
                                return;
                            };
                            let _ = stream.set_nodelay(true);
                            let _ = coordinator.send(RelayConn { token, role, stream });
                        });
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
}

/// Decode a base64url relay token. Exposed for integration tests and diagnostic tools.
pub fn token_from_b64(value: &str) -> Result<RelayToken, String> {
    let bytes = b64_decode(value)?;
    bytes
        .try_into()
        .map_err(|_| "relay token must be 32 bytes".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_header_port_is_stripped() {
        assert_eq!(host_without_port("example.com:8787"), "example.com");
        assert_eq!(host_without_port("127.0.0.1:8787"), "127.0.0.1");
        assert_eq!(host_without_port("[::1]:8787"), "::1");
        assert_eq!(host_without_port("relay.example.com"), "relay.example.com");
        assert_eq!(host_without_port(""), "127.0.0.1");
    }
}
