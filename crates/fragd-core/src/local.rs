//! Local-network mode.
//!
//! FRAGD normally runs without any internet service: the first device on a LAN
//! starts an embedded rendezvous/relay on fixed LAN ports and answers UDP
//! discovery probes; later devices find that relay automatically. If the host
//! goes away, the next reconnecting instance takes over.
//!
//! This is deliberately LAN-only: the relay binds `0.0.0.0`, never a public
//! address, and no DNS/TLS is involved. A manually configured relay still takes
//! precedence when `EngineConfig::local` is false.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use fragd_server::{start as start_relay, RunningServer, ServerConfig};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};

pub const LOCAL_WS_PORT: u16 = 8787;
pub const LOCAL_RELAY_PORT: u16 = 8788;
pub const DISCOVERY_PORT: u16 = 8789;

const DISCOVER_REQUEST: &[u8] = b"FRAGD_DISCOVER_V1";
const RELAY_REPLY_PREFIX: &str = "FRAGD_RELAY_V1 ";

/// Embedded relay + discovery responder owned by the engine while it is the
/// local-network host. Dropping this stops both.
pub struct LocalHost {
    server: Option<RunningServer>,
    responder_shutdown: Option<watch::Sender<bool>>,
    responder: Option<JoinHandle<()>>,
}

impl LocalHost {
    pub fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{LOCAL_WS_PORT}/ws")
    }
}

impl Drop for LocalHost {
    fn drop(&mut self) {
        if let Some(shutdown) = self.responder_shutdown.take() {
            let _ = shutdown.send(true);
        }
        if let Some(responder) = self.responder.take() {
            responder.abort();
        }
        // RunningServer's Drop aborts the relay and signaling tasks.
        let _ = self.server.take();
    }
}

fn discovery_targets() -> Vec<SocketAddr> {
    let mut seen: HashSet<Ipv4Addr> = HashSet::new();
    let mut targets = Vec::new();
    let push = |ip: Ipv4Addr, targets: &mut Vec<SocketAddr>, seen: &mut HashSet<Ipv4Addr>| {
        if seen.insert(ip) {
            targets.push(SocketAddr::from((ip, DISCOVERY_PORT)));
        }
    };
    push(Ipv4Addr::BROADCAST, &mut targets, &mut seen);
    push(Ipv4Addr::LOCALHOST, &mut targets, &mut seen);
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = &interface.addr {
                if !v4.is_loopback() && !v4.is_link_local() {
                    let broadcast = Ipv4Addr::from(u32::from(v4.ip) | !u32::from(v4.netmask));
                    push(broadcast, &mut targets, &mut seen);
                }
            }
        }
    }
    targets
}

fn parse_reply(data: &[u8], source: IpAddr) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?.trim();
    let mut parts = text.split_whitespace();
    if parts.next()? != "FRAGD_RELAY_V1" {
        return None;
    }
    let ws_port: u16 = parts.next()?.parse().ok()?;
    let relay_port: u16 = parts.next()?.parse().ok()?;
    if ws_port == 0 || relay_port == 0 {
        return None;
    }
    Some(format!("ws://{source}:{ws_port}/ws"))
}

/// Broadcast a discovery probe and wait for a local FRAGD relay reply.
pub async fn discover_relay(wait: Duration) -> Option<String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    socket.set_broadcast(true).ok()?;
    let targets = Arc::new(discovery_targets());
    let deadline = Instant::now() + wait;
    let mut next_probe = Instant::now();
    let mut buffer = [0u8; 128];

    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        if now >= next_probe {
            for target in targets.iter() {
                let _ = socket.send_to(DISCOVER_REQUEST, target).await;
            }
            next_probe = now + Duration::from_millis(300);
        }
        let remaining = deadline.saturating_duration_since(now);
        let step = remaining.min(Duration::from_millis(220));
        if let Ok(Ok((length, source))) = timeout(step, socket.recv_from(&mut buffer)).await {
            if let Some(url) = parse_reply(&buffer[..length], source.ip()) {
                return Some(url);
            }
        }
    }
}

async fn discovery_responder(mut shutdown: watch::Receiver<bool>) {
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await else {
        return;
    };
    let reply = format!("{RELAY_REPLY_PREFIX}{LOCAL_WS_PORT} {LOCAL_RELAY_PORT}");
    let mut buffer = [0u8; 128];
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            received = socket.recv_from(&mut buffer) => {
                if let Ok((length, source)) = received {
                    if &buffer[..length] == DISCOVER_REQUEST {
                        let _ = socket.send_to(reply.as_bytes(), source).await;
                    }
                }
            }
        }
    }
}

/// Start the embedded LAN relay (ports 8787/8788) and discovery responder.
pub async fn start_local_host() -> Result<LocalHost, String> {
    let config = ServerConfig {
        bind: SocketAddr::from((Ipv4Addr::UNSPECIFIED, LOCAL_WS_PORT)),
        relay_bind: SocketAddr::from((Ipv4Addr::UNSPECIFIED, LOCAL_RELAY_PORT)),
        relay_public_host: None,
        relay_public_port: Some(LOCAL_RELAY_PORT),
        max_forward_per_minute: 120,
        max_clients: 10_000,
    };
    let server = start_relay(config).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let responder = tokio::spawn(discovery_responder(shutdown_rx));
    Ok(LocalHost {
        server: Some(server),
        responder_shutdown: Some(shutdown_tx),
        responder: Some(responder),
    })
}

/// Find an existing local relay, or become the host if none answers.
///
/// If another instance is in the middle of starting its relay, binding fails
/// and we give discovery one more, slightly longer chance.
pub async fn resolve_local_relay(host_slot: &mut Option<LocalHost>) -> Result<String, String> {
    if let Some(host) = host_slot.as_ref() {
        return Ok(host.ws_url());
    }
    if let Some(url) = discover_relay(Duration::from_millis(800)).await {
        return Ok(url);
    }
    match start_local_host().await {
        Ok(host) => {
            let url = host.ws_url();
            *host_slot = Some(host);
            Ok(url)
        }
        Err(_) => {
            if let Some(url) = discover_relay(Duration::from_millis(2000)).await {
                Ok(url)
            } else {
                Err("No local FRAGD relay found on this network.".to_string())
            }
        }
    }
}
