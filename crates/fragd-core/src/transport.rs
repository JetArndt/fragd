use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fragd_proto::{
    b64_array, code_from_identity, verify_static_binding, Candidate, FileMeta, RelayRole,
    RelayToken, MAX_FILE_NAME_LEN, NOISE_PARAMS, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use snow::{Builder, TransportState};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::error::CoreError;
use crate::identity::Identity;

/// Plaintext bytes carried by one Noise transport message (before the 1-byte tag).
pub const CHUNK_SIZE: usize = 56 * 1024;
const MAX_FRAME: usize = 65_535;
const MAX_PLAINTEXT: usize = 60_000;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(900);
pub const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Inactivity limit for one encrypted transfer frame (send or receive).
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

const TAG_HEADER: u8 = 1;
const TAG_CHUNK: u8 = 2;
const TAG_FILE_END: u8 = 3;
const TAG_FILE_ACK: u8 = 4;
const TAG_TRANSFER_END: u8 = 5;
const TAG_TRANSFER_ACK: u8 = 6;
const TAG_ERROR: u8 = 7;
const TAG_CANCEL: u8 = 8;

#[derive(Clone, Debug)]
pub struct PeerInfo {
    pub code: String,
    pub name: String,
    pub platform: String,
}

#[derive(Deserialize)]
struct PeerBundle {
    v: u8,
    identity_pub: String,
    static_pub: String,
    static_sig: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
}

pub fn sanitize_platform(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn parse_peer_bundle(
    payload: &[u8],
    remote_static: &[u8],
    expected_code: &str,
) -> Result<PeerInfo, CoreError> {
    let bundle: PeerBundle = serde_json::from_slice(payload)
        .map_err(|_| CoreError::Crypto("peer sent an invalid identity bundle".into()))?;
    if bundle.v != PROTOCOL_VERSION {
        return Err(CoreError::Crypto(
            "peer uses an unsupported protocol version".into(),
        ));
    }
    let identity_pub: [u8; 32] =
        b64_array(&bundle.identity_pub, "peer identity key").map_err(CoreError::Crypto)?;
    let static_pub: [u8; 32] =
        b64_array(&bundle.static_pub, "peer static key").map_err(CoreError::Crypto)?;
    let static_sig: [u8; 64] =
        b64_array(&bundle.static_sig, "peer key binding").map_err(CoreError::Crypto)?;
    if static_pub.as_slice() != remote_static {
        return Err(CoreError::Crypto(
            "peer static key does not match the handshake".into(),
        ));
    }
    if !verify_static_binding(&identity_pub, &static_pub, &static_sig) {
        return Err(CoreError::Crypto(
            "peer identity does not authorize its static key".into(),
        ));
    }
    let code = code_from_identity(&identity_pub);
    if code != expected_code {
        return Err(CoreError::Crypto(format!(
            "identity mismatch: expected {expected_code}, connected to {code}"
        )));
    }
    Ok(PeerInfo {
        code,
        name: sanitize_display_name(&bundle.name),
        platform: sanitize_platform(&bundle.platform),
    })
}

pub fn sanitize_display_name(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "FRAGD device".to_string()
    } else {
        trimmed.to_string()
    }
}

async fn write_raw_frame(stream: &mut TcpStream, data: &[u8]) -> Result<(), CoreError> {
    let len = u16::try_from(data.len())
        .map_err(|_| CoreError::Protocol("frame is too large".to_string()))?;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(data).await?;
    Ok(())
}

async fn read_raw_frame(stream: &mut TcpStream) -> Result<Vec<u8>, CoreError> {
    let mut header = [0u8; 2];
    stream.read_exact(&mut header).await?;
    let len = u16::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(CoreError::Protocol("invalid frame length".to_string()));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

/// End-to-end encrypted, mutually authenticated channel over a TCP stream.
pub struct SecureChannel {
    transport: TransportState,
    stream: TcpStream,
}

impl SecureChannel {
    pub async fn send_frame(&mut self, plaintext: &[u8]) -> Result<(), CoreError> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(CoreError::Protocol("plaintext frame is too large".into()));
        }
        let mut ciphertext = vec![0u8; plaintext.len() + 32];
        let n = self.transport.write_message(plaintext, &mut ciphertext)?;
        ciphertext.truncate(n);
        timeout(
            FRAME_TIMEOUT,
            write_raw_frame(&mut self.stream, &ciphertext),
        )
        .await
        .map_err(|_| CoreError::Message("The connection stalled while sending.".to_string()))?
    }

    pub async fn recv_frame(&mut self) -> Result<Vec<u8>, CoreError> {
        let ciphertext = timeout(FRAME_TIMEOUT, read_raw_frame(&mut self.stream))
            .await
            .map_err(|_| {
                CoreError::Message("The connection stalled while waiting for data.".to_string())
            })??;
        if ciphertext.len() < 16 {
            return Err(CoreError::Protocol("truncated encrypted frame".into()));
        }
        let mut plaintext = vec![0u8; ciphertext.len()];
        let n = self.transport.read_message(&ciphertext, &mut plaintext)?;
        plaintext.truncate(n);
        Ok(plaintext)
    }
}

/// Run the Noise XX handshake as initiator (sender) and authenticate the peer.
pub async fn noise_initiator(
    mut stream: TcpStream,
    identity: &Identity,
    expected_peer_code: &str,
    device_name: &str,
) -> Result<(SecureChannel, PeerInfo), CoreError> {
    let _ = stream.set_nodelay(true);
    let params = NOISE_PARAMS
        .parse()
        .map_err(|e| CoreError::Crypto(format!("bad Noise parameters: {e}")))?;
    let mut handshake = Builder::new(params)
        .local_private_key(identity.static_private_bytes())
        .build_initiator()
        .map_err(|e| CoreError::Crypto(e.to_string()))?;

    let mut buf = vec![0u8; MAX_FRAME];
    let n = handshake.write_message(&[], &mut buf)?;
    write_raw_frame(&mut stream, &buf[..n]).await?;

    let msg = read_raw_frame(&mut stream).await?;
    let mut payload = vec![0u8; MAX_FRAME];
    let n = handshake.read_message(&msg, &mut payload)?;
    let remote_static = handshake
        .get_remote_static()
        .ok_or_else(|| CoreError::Crypto("peer did not send a static key".into()))?
        .to_vec();
    let peer = parse_peer_bundle(&payload[..n], &remote_static, expected_peer_code)?;

    let bundle = identity.handshake_payload(device_name);
    let n = handshake.write_message(&bundle, &mut buf)?;
    write_raw_frame(&mut stream, &buf[..n]).await?;

    let transport = handshake
        .into_transport_mode()
        .map_err(|e| CoreError::Crypto(e.to_string()))?;
    Ok((SecureChannel { transport, stream }, peer))
}

/// Run the Noise XX handshake as responder (recipient) and authenticate the peer.
pub async fn noise_responder(
    mut stream: TcpStream,
    identity: &Identity,
    expected_peer_code: &str,
    device_name: &str,
) -> Result<(SecureChannel, PeerInfo), CoreError> {
    let _ = stream.set_nodelay(true);
    let params = NOISE_PARAMS
        .parse()
        .map_err(|e| CoreError::Crypto(format!("bad Noise parameters: {e}")))?;
    let mut handshake = Builder::new(params)
        .local_private_key(identity.static_private_bytes())
        .build_responder()
        .map_err(|e| CoreError::Crypto(e.to_string()))?;

    let mut buf = vec![0u8; MAX_FRAME];

    let msg = read_raw_frame(&mut stream).await?;
    let mut payload = vec![0u8; MAX_FRAME];
    handshake.read_message(&msg, &mut payload)?;

    let bundle = identity.handshake_payload(device_name);
    let n = handshake.write_message(&bundle, &mut buf)?;
    write_raw_frame(&mut stream, &buf[..n]).await?;

    let msg = read_raw_frame(&mut stream).await?;
    let n = handshake.read_message(&msg, &mut payload)?;
    let remote_static = handshake
        .get_remote_static()
        .ok_or_else(|| CoreError::Crypto("peer did not send a static key".into()))?
        .to_vec();
    let peer = parse_peer_bundle(&payload[..n], &remote_static, expected_peer_code)?;

    let transport = handshake
        .into_transport_mode()
        .map_err(|e| CoreError::Crypto(e.to_string()))?;
    Ok((SecureChannel { transport, stream }, peer))
}

pub async fn open_relay_stream(
    host: &str,
    port: u16,
    token: &RelayToken,
    role: RelayRole,
) -> Result<TcpStream, CoreError> {
    let address = relay_socket_address(host, port);
    let mut stream = tokio::time::timeout(RELAY_CONNECT_TIMEOUT, TcpStream::connect(&address))
        .await
        .map_err(|_| CoreError::Message("relay connection timed out".into()))?
        .map_err(|e| CoreError::Message(format!("cannot reach relay: {e}")))?;
    let preamble = fragd_proto::encode_relay_preamble(token, role);
    stream.write_all(&preamble).await?;
    Ok(stream)
}

pub fn relay_socket_address(host: &str, port: u16) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn local_candidates(port: u16, announce_addr: Option<&str>) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut seen: HashSet<IpAddr> = HashSet::new();
    let push = |ip: IpAddr, out: &mut Vec<Candidate>, seen: &mut HashSet<IpAddr>| {
        if seen.insert(ip) {
            out.push(Candidate {
                host: ip.to_string(),
                port,
            });
        }
    };

    if let Some(extra) = announce_addr {
        if let Ok(ip) = extra.trim().parse::<IpAddr>() {
            push(ip, &mut out, &mut seen);
        }
    }
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for iface in interfaces {
            match iface.ip() {
                IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => {
                    push(IpAddr::V4(v4), &mut out, &mut seen);
                }
                _ => {}
            }
        }
    }
    // Useful when both instances run on one machine.
    push(IpAddr::V4(Ipv4Addr::LOCALHOST), &mut out, &mut seen);
    out.truncate(12);
    out
}

pub fn valid_candidates(candidates: &[Candidate]) -> bool {
    !candidates.is_empty()
        && candidates.len() <= 32
        && candidates
            .iter()
            .all(|c| c.port != 0 && c.host.parse::<IpAddr>().is_ok() && c.host.len() <= 45)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferHeader {
    pub v: u8,
    pub request_id: String,
    pub files: Vec<FileMeta>,
    pub total_size: u64,
}

impl TransferHeader {
    pub fn new(request_id: &str, files: Vec<FileMeta>, total_size: u64) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            request_id: request_id.to_string(),
            files,
            total_size,
        }
    }
}

fn encode_error_frame(message: &str) -> Vec<u8> {
    let safe: String = message.chars().take(300).collect();
    let mut frame = Vec::with_capacity(1 + safe.len());
    frame.push(TAG_ERROR);
    frame.extend_from_slice(safe.as_bytes());
    frame
}

fn error_text(frame: &[u8]) -> String {
    let text = String::from_utf8_lossy(&frame[1..]).trim().to_string();
    if text.is_empty() {
        "peer reported an error".to_string()
    } else {
        text
    }
}

async fn fail_peer(channel: &mut SecureChannel, message: &str) -> CoreError {
    let _ = channel.send_frame(&encode_error_frame(message)).await;
    CoreError::Transfer(message.to_string())
}

/// Stream files over an established secure channel. Every file is hashed with
/// BLAKE3 and explicitly acknowledged by the recipient before moving on.
pub async fn send_files<F>(
    channel: &mut SecureChannel,
    header: &TransferHeader,
    paths: &[PathBuf],
    progress: &mut F,
) -> Result<(), CoreError>
where
    F: FnMut(u64, Option<&str>),
{
    if paths.len() != header.files.len() {
        return Err(CoreError::Transfer(
            "file list changed before sending".into(),
        ));
    }
    let header_json = serde_json::to_vec(header)?;
    let mut frame = Vec::with_capacity(1 + header_json.len());
    frame.push(TAG_HEADER);
    frame.extend_from_slice(&header_json);
    channel.send_frame(&frame).await?;

    let mut processed: u64 = 0;
    let mut buf = vec![0u8; CHUNK_SIZE];

    for (index, (meta, path)) in header.files.iter().zip(paths.iter()).enumerate() {
        let mut file = match File::open(path).await {
            Ok(file) => file,
            Err(e) => {
                let msg = format!("Cannot open '{}': {}", meta.name, e.kind());
                return Err(fail_peer(channel, &msg).await);
            }
        };
        let actual_size = match file.metadata().await {
            Ok(m) => m.len(),
            Err(e) => {
                let msg = format!("Cannot inspect '{}': {}", meta.name, e.kind());
                return Err(fail_peer(channel, &msg).await);
            }
        };
        if actual_size != meta.size {
            let msg = format!("'{}' changed since the request was created", meta.name);
            return Err(fail_peer(channel, &msg).await);
        }

        let mut hasher = blake3::Hasher::new();
        let mut offset: u64 = 0;
        loop {
            let n = match file.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    let msg = format!("Cannot read '{}': {}", meta.name, e.kind());
                    return Err(fail_peer(channel, &msg).await);
                }
            };
            if n == 0 {
                break;
            }
            offset += n as u64;
            if offset > meta.size {
                let msg = format!("'{}' grew while it was being sent", meta.name);
                return Err(fail_peer(channel, &msg).await);
            }
            hasher.update(&buf[..n]);
            let mut chunk = Vec::with_capacity(1 + n);
            chunk.push(TAG_CHUNK);
            chunk.extend_from_slice(&buf[..n]);
            channel.send_frame(&chunk).await?;
            progress(processed + offset, Some(&meta.name));
        }
        if offset != meta.size {
            let msg = format!("'{}' shrank while it was being sent", meta.name);
            return Err(fail_peer(channel, &msg).await);
        }

        let hash = hasher.finalize();
        let mut end = Vec::with_capacity(33);
        end.push(TAG_FILE_END);
        end.extend_from_slice(hash.as_bytes());
        channel.send_frame(&end).await?;

        let ack = channel.recv_frame().await?;
        match ack.first().copied() {
            Some(TAG_FILE_ACK) => {}
            Some(TAG_ERROR) => return Err(CoreError::Transfer(error_text(&ack))),
            Some(TAG_CANCEL) => return Err(CoreError::Cancelled),
            _ => {
                return Err(CoreError::Protocol(format!(
                    "unexpected acknowledgement for file {}",
                    index + 1
                )))
            }
        }
        processed += meta.size;
    }

    channel.send_frame(&[TAG_TRANSFER_END]).await?;
    let ack = channel.recv_frame().await?;
    match ack.first().copied() {
        Some(TAG_TRANSFER_ACK) => Ok(()),
        Some(TAG_ERROR) => Err(CoreError::Transfer(error_text(&ack))),
        Some(TAG_CANCEL) => Err(CoreError::Cancelled),
        _ => Err(CoreError::Protocol(
            "unexpected final acknowledgement".into(),
        )),
    }
}

/// Removes any files created by an in-progress receive if it does not finish.
pub struct ReceiveGuard {
    created: Vec<PathBuf>,
    armed: bool,
}

impl ReceiveGuard {
    pub fn new() -> Self {
        Self {
            created: Vec::new(),
            armed: true,
        }
    }

    fn track(&mut self, path: PathBuf) {
        self.created.push(path);
    }

    fn replace_last(&mut self, path: PathBuf) {
        if let Some(last) = self.created.last_mut() {
            *last = path;
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Default for ReceiveGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ReceiveGuard {
    fn drop(&mut self) {
        if self.armed {
            for path in &self.created {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn receive_files<F>(
    channel: &mut SecureChannel,
    expected_request_id: &str,
    expected_files: &[FileMeta],
    expected_total: u64,
    target_dir: &Path,
    guard: &mut ReceiveGuard,
    progress: &mut F,
) -> Result<(), CoreError>
where
    F: FnMut(u64, Option<&str>),
{
    let frame = channel.recv_frame().await?;
    if frame.first().copied() != Some(TAG_HEADER) {
        return Err(fail_peer(channel, "expected transfer header").await);
    }
    let header: TransferHeader = match serde_json::from_slice(&frame[1..]) {
        Ok(header) => header,
        Err(_) => return Err(fail_peer(channel, "invalid transfer header").await),
    };
    if header.v != PROTOCOL_VERSION
        || header.request_id != expected_request_id
        || header.files != expected_files
        || header.total_size != expected_total
    {
        return Err(fail_peer(channel, "transfer does not match the approved request").await);
    }

    if let Err(e) = fs::create_dir_all(target_dir).await {
        let msg = format!("Cannot create destination folder: {}", e.kind());
        return Err(fail_peer(channel, &msg).await);
    }
    let names = plan_unique_names(&header.files, target_dir).await;

    let mut processed: u64 = 0;

    for (index, meta) in header.files.iter().enumerate() {
        let temp_path = target_dir.join(format!(
            ".fragd-{}-{index}.part",
            fragd_proto::short_id(&header.request_id)
        ));
        guard.track(temp_path.clone());
        let mut file = match File::create(&temp_path).await {
            Ok(file) => file,
            Err(e) => {
                let msg = format!("Cannot create '{}': {}", names[index], e.kind());
                return Err(fail_peer(channel, &msg).await);
            }
        };

        let mut hasher = blake3::Hasher::new();
        let mut offset: u64 = 0;
        loop {
            let frame = channel.recv_frame().await?;
            let Some(&tag) = frame.first() else {
                let msg = "empty data frame".to_string();
                return Err(fail_peer(channel, &msg).await);
            };
            match tag {
                TAG_CHUNK => {
                    let data = &frame[1..];
                    offset = offset.saturating_add(data.len() as u64);
                    if offset > meta.size {
                        let msg = format!("'{}' exceeded its declared size", meta.name);
                        return Err(fail_peer(channel, &msg).await);
                    }
                    if let Err(e) = file.write_all(data).await {
                        let msg = format!("Cannot write '{}': {}", names[index], e.kind());
                        return Err(fail_peer(channel, &msg).await);
                    }
                    hasher.update(data);
                    progress(processed + offset, Some(&meta.name));
                }
                TAG_FILE_END => {
                    if frame.len() != 33 {
                        let msg = "invalid file checksum frame".to_string();
                        return Err(fail_peer(channel, &msg).await);
                    }
                    if offset != meta.size {
                        let msg = format!("'{}' arrived incomplete", meta.name);
                        return Err(fail_peer(channel, &msg).await);
                    }
                    if let Err(e) = file.flush().await {
                        let msg = format!("Cannot flush '{}': {}", names[index], e.kind());
                        return Err(fail_peer(channel, &msg).await);
                    }
                    drop(file);
                    let expected_hash = hasher.finalize();
                    if expected_hash.as_bytes() != &frame[1..33] {
                        let _ = fs::remove_file(&temp_path).await;
                        let msg = format!("Checksum mismatch for '{}'", meta.name);
                        return Err(fail_peer(channel, &msg).await);
                    }
                    let final_path = target_dir.join(&names[index]);
                    if let Err(e) = fs::rename(&temp_path, &final_path).await {
                        let _ = fs::remove_file(&temp_path).await;
                        let msg = format!("Cannot save '{}': {}", names[index], e.kind());
                        return Err(fail_peer(channel, &msg).await);
                    }
                    guard.replace_last(final_path);
                    channel.send_frame(&[TAG_FILE_ACK]).await?;
                    break;
                }
                TAG_ERROR => return Err(CoreError::Transfer(error_text(&frame))),
                TAG_CANCEL => return Err(CoreError::Cancelled),
                other => {
                    let msg = format!("unexpected frame type {other}");
                    return Err(fail_peer(channel, &msg).await);
                }
            }
        }
        processed += meta.size;
    }

    let frame = channel.recv_frame().await?;
    match frame.first().copied() {
        Some(TAG_TRANSFER_END) => {
            channel.send_frame(&[TAG_TRANSFER_ACK]).await?;
        }
        Some(TAG_ERROR) => return Err(CoreError::Transfer(error_text(&frame))),
        Some(TAG_CANCEL) => return Err(CoreError::Cancelled),
        _ => return Err(fail_peer(channel, "expected end of transfer").await),
    }

    guard.disarm();
    progress(expected_total, None);
    Ok(())
}

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Convert an untrusted remote file name into a safe single path component.
pub fn safe_file_name(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect();
    while cleaned.ends_with('.') || cleaned.ends_with(' ') {
        cleaned.pop();
    }
    while cleaned.starts_with(' ') {
        cleaned.remove(0);
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = "file".to_string();
    }
    if cleaned.len() > 160 {
        let mut truncated = String::new();
        for ch in cleaned.chars() {
            if truncated.len() + ch.len_utf8() > 160 {
                break;
            }
            truncated.push(ch);
        }
        while truncated.ends_with('.') || truncated.ends_with(' ') {
            truncated.pop();
        }
        cleaned = if truncated.is_empty() {
            "file".to_string()
        } else {
            truncated
        };
    }
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&stem.as_str()) {
        cleaned.insert(0, '_');
    }
    cleaned.chars().take(MAX_FILE_NAME_LEN).collect()
}

fn add_suffix(name: &str, suffix: &str) -> String {
    match name.rfind('.') {
        Some(pos) if pos > 0 => format!("{}{}{}", &name[..pos], suffix, &name[pos..]),
        _ => format!("{name}{suffix}"),
    }
}

async fn plan_unique_names(files: &[FileMeta], target_dir: &Path) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    if let Ok(mut entries) = fs::read_dir(target_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            used.insert(entry.file_name().to_string_lossy().to_lowercase());
        }
    }
    let mut names = Vec::with_capacity(files.len());
    for meta in files {
        let base = safe_file_name(&meta.name);
        let mut candidate = base.clone();
        let mut n = 1usize;
        while used.contains(&candidate.to_lowercase()) || target_dir.join(&candidate).exists() {
            candidate = add_suffix(&base, &format!(" ({n})"));
            n += 1;
        }
        used.insert(candidate.to_lowercase());
        names.push(candidate);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_confined_to_one_component() {
        assert_eq!(safe_file_name("../../etc/passwd"), "....etcpasswd");
        assert!(!safe_file_name("../../etc/passwd").contains('/'));
        assert!(!safe_file_name("..\\..\\secret.txt").contains('\\'));
        assert_eq!(safe_file_name(".."), "file");
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(safe_file_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_file_name("report:final?.pdf"), "report_final_.pdf");
        assert_eq!(safe_file_name("trailing... "), "trailing");
        assert_eq!(safe_file_name("normal name.tar.gz"), "normal name.tar.gz");
    }

    #[test]
    fn suffix_is_inserted_before_extension() {
        assert_eq!(add_suffix("photo.jpg", " (1)"), "photo (1).jpg");
        assert_eq!(add_suffix("README", " (2)"), "README (2)");
        assert_eq!(add_suffix(".hidden", " (1)"), ".hidden (1)");
    }

    #[test]
    fn candidates_validation_accepts_ip_literals_only() {
        let ok = vec![Candidate {
            host: "192.168.1.4".into(),
            port: 5000,
        }];
        assert!(valid_candidates(&ok));
        let bad = vec![Candidate {
            host: "evil.example".into(),
            port: 5000,
        }];
        assert!(!valid_candidates(&bad));
        assert!(!valid_candidates(&[]));
    }
}
