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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{timeout, timeout_at, Instant};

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

/// Ask one IPv4 address whether it is running a FRAGD relay. The embedded
/// server answers `/healthz` with `ok fragd-relay`, which lets a client find a
/// host on its subnet even when UDP broadcast is filtered.
pub async fn probe_relay_http(ip: Ipv4Addr) -> Option<String> {
    let mut stream = timeout(
        Duration::from_millis(180),
        TcpStream::connect(SocketAddr::from((ip, LOCAL_WS_PORT))),
    )
    .await
    .ok()?
    .ok()?;
    let request =
        format!("GET /healthz HTTP/1.0\r\nHost: {ip}:{LOCAL_WS_PORT}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut buffer: Vec<u8> = Vec::with_capacity(256);
    let read = timeout(Duration::from_millis(350), async {
        let mut chunk = [0u8; 256];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    buffer.extend_from_slice(&chunk[..count]);
                    if buffer.len() >= 512 {
                        break;
                    }
                }
            }
        }
    })
    .await;
    if read.is_err() || buffer.is_empty() {
        return None;
    }
    let response = String::from_utf8_lossy(&buffer).to_ascii_lowercase();
    if response.contains(" 200") && response.contains("fragd-relay") {
        Some(format!("ws://{ip}:{LOCAL_WS_PORT}/ws"))
    } else {
        None
    }
}

/// Local IPv4 addresses of interfaces that can reach a LAN, even if `if_addrs`
/// returns nothing (some Android builds restrict interface enumeration). A UDP
/// `connect` selects a route without transmitting any packets.
async fn active_local_ipv4s() -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    if let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await {
        // TEST-NET-1 address: only used to ask the OS which local address a
        // default route would use. No packet is sent by UDP connect.
        if socket
            .connect((Ipv4Addr::new(192, 0, 2, 1), 80))
            .await
            .is_ok()
        {
            if let Ok(local) = socket.local_addr() {
                if let IpAddr::V4(v4) = local.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() {
                        found.push(v4);
                    }
                }
            }
        }
    }
    found
}

/// Fallback when UDP broadcast is filtered (common on guest Wi-Fi, Android
/// power-save multicast filters and some switches): probe port 8787 on the
/// local IPv4 /24 and identify a FRAGD host through `/healthz`.
pub async fn scan_for_local_relay(budget: Duration) -> Option<String> {
    let deadline = Instant::now() + budget;
    let mut targets: Vec<Ipv4Addr> = Vec::new();
    let mut seen: HashSet<Ipv4Addr> = HashSet::new();
    let mut locals: Vec<Ipv4Addr> = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = &interface.addr {
                if v4.is_loopback() || v4.is_link_local() {
                    continue;
                }
                locals.push(v4.ip);
            }
        }
    }
    for ip in active_local_ipv4s().await {
        if !locals.contains(&ip) {
            locals.push(ip);
        }
    }
    for local_ip in locals {
        let local = u32::from(local_ip);
        let base = local & 0xFFFF_FF00;
        for host in 1..=254u32 {
            let candidate = Ipv4Addr::from(base | host);
            if candidate != local_ip && seen.insert(candidate) {
                targets.push(candidate);
            }
        }
    }
    if targets.is_empty() {
        return None;
    }

    let permits = Arc::new(Semaphore::new(256));
    let mut tasks = JoinSet::new();
    for ip in targets {
        let permits = permits.clone();
        tasks.spawn(async move {
            let _permit = permits.acquire_owned().await.ok()?;
            probe_relay_http(ip).await
        });
    }
    loop {
        match timeout_at(deadline, tasks.join_next()).await {
            Ok(Some(Ok(Some(url)))) => return Some(url),
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => return None,
        }
    }
}

/// Find an existing local relay, or become the host if allowed and none answers.
///
/// Android is client-only (`allow_host = false`) so a phone never splits the
/// LAN into a second relay. A PC tries UDP discovery, then a quick subnet scan
/// for a FRAGD host, and only then starts its embedded relay.
pub async fn resolve_local_relay(
    host_slot: &mut Option<LocalHost>,
    allow_host: bool,
) -> Result<String, String> {
    if let Some(host) = host_slot.as_ref() {
        return Ok(host.ws_url());
    }
    if let Some(url) = discover_relay(Duration::from_millis(700)).await {
        return Ok(url);
    }
    if let Some(url) = scan_for_local_relay(Duration::from_millis(2500)).await {
        return Ok(url);
    }
    if !allow_host {
        return Err("No FRAGD host found on this network. Open FRAGD on a PC.".to_string());
    }
    match start_local_host().await {
        Ok(host) => {
            let url = host.ws_url();
            *host_slot = Some(host);
            Ok(url)
        }
        Err(_) => {
            // Another instance won the bind race or is still starting.
            if let Some(url) = discover_relay(Duration::from_millis(2000)).await {
                Ok(url)
            } else if let Some(url) = scan_for_local_relay(Duration::from_millis(2000)).await {
                Ok(url)
            } else {
                Err("No local FRAGD relay found on this network.".to_string())
            }
        }
    }
}
