//! Wire types and cryptographic identity rules shared by the FRAGD core and relay.
//!
//! Everything in this crate is transport-independent. The relay uses these
//! definitions to authenticate registrations and route opaque signed signals;
//! the core uses them to create and verify those signals and to run the
//! end-to-end encrypted peer channel.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u8 = 1;
pub const CODE_LEN: usize = 6;
pub const CODE_SPACE: u64 = 36 * 36 * 36 * 36 * 36 * 36;
pub const MAX_FILES: usize = 2_000;
pub const MAX_FILE_SIZE: u64 = 1 << 40; // 1 TiB
pub const MAX_TOTAL_SIZE: u64 = 4 << 40; // 4 TiB
pub const MAX_FILE_NAME_LEN: usize = 255;
pub const MAX_SIGNAL_BYTES: usize = 1024 * 1024;
pub const REQUEST_MAX_AGE_SECS: u64 = 600;
pub const REQUEST_FUTURE_SKEW_SECS: u64 = 120;
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const RELAY_MAGIC: [u8; 4] = *b"FRGD";
pub const RELAY_VERSION: u8 = 1;
pub const RELAY_PREAMBLE_LEN: usize = 4 + 1 + 1 + 32;

const CODE_CONTEXT: &str = "FRAGD device code v1";
const STATIC_KEY_CONTEXT: &[u8] = b"FRAGD static key binding v1\n";
const REGISTER_CONTEXT: &[u8] = b"FRAGD register v1\n";
const REQUEST_CONTEXT: &[u8] = b"FRAGD transfer request v1\n";

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64_decode(input: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|_| "invalid base64url value".to_string())
}

pub fn b64_array<const N: usize>(input: &str, what: &str) -> Result<[u8; N], String> {
    let bytes = b64_decode(input).map_err(|e| format!("{what}: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("{what}: expected {N} bytes"))
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn is_valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn new_request_id() -> String {
    hex_encode(&random_bytes::<16>())
}

/// Normalize user input into a device code. Codes are exactly six lowercase
/// ASCII letters or digits.
pub fn normalize_code(input: &str) -> Result<String, String> {
    let code = input.trim().to_ascii_lowercase();
    if code.len() != CODE_LEN
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err("Device codes are exactly 6 characters (a-z, 0-9).".to_string());
    }
    Ok(code)
}

/// Derive the public six-character device code from an Ed25519 identity key.
///
/// The code is a short fingerprint: 36^6 possible values. It lets the peer
/// verify during the Noise handshake that it reached the identity matching the
/// code the user typed, without trusting the relay's routing table.
pub fn code_from_identity(identity_pub: &[u8; 32]) -> String {
    let hash = blake3::derive_key(CODE_CONTEXT, identity_pub);
    let n = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) as u64 % CODE_SPACE;
    let mut out = [b'0'; CODE_LEN];
    let mut value = n;
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8(out.to_vec()).expect("base36 alphabet is ASCII")
}

pub fn verifying_key_from_b64(identity_pub: &str) -> Result<VerifyingKey, String> {
    let bytes: [u8; 32] = b64_array(identity_pub, "identity key")?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| "invalid identity key".to_string())
}

/// Sign the binding between the long-term Ed25519 identity and the X25519
/// static key used by Noise.
pub fn sign_static_binding(signing_key: &SigningKey, static_pub: &[u8; 32]) -> [u8; 64] {
    let mut message = Vec::with_capacity(STATIC_KEY_CONTEXT.len() + 32);
    message.extend_from_slice(STATIC_KEY_CONTEXT);
    message.extend_from_slice(static_pub);
    signing_key.sign(&message).to_bytes()
}

pub fn verify_static_binding(
    identity_pub: &[u8; 32],
    static_pub: &[u8; 32],
    signature: &[u8; 64],
) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(identity_pub) else {
        return false;
    };
    let mut message = Vec::with_capacity(STATIC_KEY_CONTEXT.len() + 32);
    message.extend_from_slice(STATIC_KEY_CONTEXT);
    message.extend_from_slice(static_pub);
    key.verify(&message, &Signature::from_bytes(signature))
        .is_ok()
}

pub fn registration_signing_bytes(
    nonce: &[u8],
    identity_pub: &[u8; 32],
    static_pub: &[u8; 32],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(REGISTER_CONTEXT.len() + nonce.len() + 64);
    out.extend_from_slice(REGISTER_CONTEXT);
    out.extend_from_slice(nonce);
    out.extend_from_slice(identity_pub);
    out.extend_from_slice(static_pub);
    out
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

pub fn validate_file_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_FILE_NAME_LEN {
        return Err("file name is empty or too long".to_string());
    }
    if name == "." || name == ".." {
        return Err("invalid file name".to_string());
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control() || c == '\0')
    {
        return Err("file name contains a path separator or control character".to_string());
    }
    Ok(())
}

pub fn validate_files(files: &[FileMeta], total_size: u64) -> Result<(), String> {
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(format!("a transfer needs between 1 and {MAX_FILES} files"));
    }
    let mut sum: u64 = 0;
    for file in files {
        validate_file_name(&file.name)?;
        if file.size > MAX_FILE_SIZE {
            return Err(format!("file '{}' is too large", file.name));
        }
        sum = sum
            .checked_add(file.size)
            .ok_or_else(|| "total transfer size overflows".to_string())?;
    }
    if sum != total_size {
        return Err("total size does not match file list".to_string());
    }
    if total_size > MAX_TOTAL_SIZE {
        return Err("transfer is too large".to_string());
    }
    Ok(())
}

/// The part of a transfer request that is covered by the sender's signature.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestBody {
    pub v: u8,
    pub request_id: String,
    pub from: String,
    pub to: String,
    pub created_at: u64,
    #[serde(default)]
    pub sender_name: String,
    pub files: Vec<FileMeta>,
    pub total_size: u64,
    pub identity_pub: String,
    pub static_pub: String,
    pub static_sig: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestEnvelope {
    #[serde(flatten)]
    pub body: RequestBody,
    pub sig: String,
}

impl RequestEnvelope {
    pub fn sign(body: RequestBody, signing_key: &SigningKey) -> Result<Self, String> {
        body.validate_shape()?;
        if code_from_identity(&signing_key.verifying_key().to_bytes()) != body.from {
            return Err("request 'from' does not match the signing identity".to_string());
        }
        let sig = signing_key.sign(&Self::signing_bytes(&body)?).to_bytes();
        Ok(Self {
            body,
            sig: b64_encode(&sig),
        })
    }

    fn signing_bytes(body: &RequestBody) -> Result<Vec<u8>, String> {
        let json = serde_json::to_vec(body).map_err(|e| format!("encode request: {e}"))?;
        let mut out = Vec::with_capacity(REQUEST_CONTEXT.len() + json.len());
        out.extend_from_slice(REQUEST_CONTEXT);
        out.extend_from_slice(&json);
        Ok(out)
    }

    /// Full verification of the signed sender identity, file list and static key.
    pub fn verify(&self) -> Result<(), String> {
        self.body.validate_shape()?;
        let identity_pub: [u8; 32] = b64_array(&self.body.identity_pub, "identity key")?;
        let static_pub: [u8; 32] = b64_array(&self.body.static_pub, "static key")?;
        let static_sig: [u8; 64] = b64_array(&self.body.static_sig, "static key signature")?;
        let sig: [u8; 64] = b64_array(&self.sig, "request signature")?;
        if code_from_identity(&identity_pub) != self.body.from {
            return Err("sender code does not match sender identity".to_string());
        }
        if !verify_static_binding(&identity_pub, &static_pub, &static_sig) {
            return Err("sender static key is not bound to its identity".to_string());
        }
        let key = verifying_key_from_b64(&self.body.identity_pub)?;
        key.verify(
            &Self::signing_bytes(&self.body)?,
            &Signature::from_bytes(&sig),
        )
        .map_err(|_| "sender signature is invalid".to_string())?;
        Ok(())
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        let created = self.body.created_at;
        created <= now.saturating_add(REQUEST_FUTURE_SKEW_SECS)
            && now <= created.saturating_add(REQUEST_MAX_AGE_SECS)
    }
}

impl RequestBody {
    fn validate_shape(&self) -> Result<(), String> {
        if self.v != PROTOCOL_VERSION {
            return Err("unsupported protocol version".to_string());
        }
        if !is_valid_id(&self.request_id) {
            return Err("invalid request id".to_string());
        }
        normalize_code(&self.from).map_err(|_| "invalid sender code".to_string())?;
        normalize_code(&self.to).map_err(|_| "invalid recipient code".to_string())?;
        if self.from == self.to {
            return Err("cannot send a transfer to the same device".to_string());
        }
        if self.sender_name.chars().count() > 64 || self.sender_name.chars().any(char::is_control) {
            return Err("invalid sender name".to_string());
        }
        validate_files(&self.files, self.total_size)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Candidate {
    /// IP address literal (IPv4 or IPv6, without brackets).
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignalPayload {
    Request {
        envelope: RequestEnvelope,
    },
    Accept {
        request_id: String,
        candidates: Vec<Candidate>,
        relay_token: String,
    },
    Decline {
        request_id: String,
    },
    Cancel {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl SignalPayload {
    pub fn request_id(&self) -> &str {
        match self {
            SignalPayload::Request { envelope } => &envelope.body.request_id,
            SignalPayload::Accept { request_id, .. }
            | SignalPayload::Decline { request_id }
            | SignalPayload::Cancel { request_id, .. } => request_id,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        v: u8,
        code: String,
        identity_pub: String,
        static_pub: String,
        sig: String,
    },
    Forward {
        to: String,
        payload: SignalPayload,
    },
    Ping,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Challenge {
        nonce: String,
    },
    Welcome {
        v: u8,
        code: String,
        relay_host: String,
        relay_port: u16,
        server_time: u64,
    },
    Forward {
        from: String,
        payload: SignalPayload,
    },
    Error {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    Pong,
}

/// Verify a client's answer to a registration challenge and return its code.
pub fn verify_hello(
    nonce: &[u8],
    v: u8,
    code: &str,
    identity_pub_b64: &str,
    static_pub_b64: &str,
    sig_b64: &str,
) -> Result<String, String> {
    if v != PROTOCOL_VERSION {
        return Err("unsupported protocol version".to_string());
    }
    let code = normalize_code(code)?;
    let identity_pub: [u8; 32] = b64_array(identity_pub_b64, "identity key")?;
    let static_pub: [u8; 32] = b64_array(static_pub_b64, "static key")?;
    let sig: [u8; 64] = b64_array(sig_b64, "registration signature")?;
    if code_from_identity(&identity_pub) != code {
        return Err("device code does not match identity".to_string());
    }
    let key = VerifyingKey::from_bytes(&identity_pub).map_err(|_| "invalid identity key")?;
    key.verify(
        &registration_signing_bytes(nonce, &identity_pub, &static_pub),
        &Signature::from_bytes(&sig),
    )
    .map_err(|_| "registration signature is invalid".to_string())?;
    Ok(code)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RelayRole {
    Initiator = 0,
    Responder = 1,
}

impl RelayRole {
    pub fn opposite(self) -> Self {
        match self {
            RelayRole::Initiator => RelayRole::Responder,
            RelayRole::Responder => RelayRole::Initiator,
        }
    }
}

pub type RelayToken = [u8; 32];

pub fn random_relay_token() -> RelayToken {
    random_bytes::<32>()
}

pub fn encode_relay_preamble(token: &RelayToken, role: RelayRole) -> [u8; RELAY_PREAMBLE_LEN] {
    let mut out = [0u8; RELAY_PREAMBLE_LEN];
    out[0..4].copy_from_slice(&RELAY_MAGIC);
    out[4] = RELAY_VERSION;
    out[5] = role as u8;
    out[6..38].copy_from_slice(token);
    out
}

pub fn decode_relay_preamble(
    buf: &[u8; RELAY_PREAMBLE_LEN],
) -> Result<(RelayRole, RelayToken), String> {
    if buf[0..4] != RELAY_MAGIC {
        return Err("bad relay magic".to_string());
    }
    if buf[4] != RELAY_VERSION {
        return Err("unsupported relay version".to_string());
    }
    let role = match buf[5] {
        0 => RelayRole::Initiator,
        1 => RelayRole::Responder,
        _ => return Err("bad relay role".to_string()),
    };
    let mut token = [0u8; 32];
    token.copy_from_slice(&buf[6..38]);
    Ok((role, token))
}

/// A short, stable, non-cryptographic label for a request id (used in folders).
pub fn short_id(id: &str) -> &str {
    &id[..id.len().min(8)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    #[test]
    fn codes_are_six_lowercase_alphanumerics() {
        let key = test_signing_key();
        let code = code_from_identity(&key.verifying_key().to_bytes());
        assert_eq!(code.len(), 6);
        assert!(code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        assert_eq!(normalize_code("  K7M2X9 ").unwrap(), "k7m2x9");
        assert!(normalize_code("abc").is_err());
        assert!(normalize_code("abcde!").is_err());
        assert!(normalize_code("abcdefg").is_err());
    }

    #[test]
    fn request_envelope_round_trip_and_tamper_detection() {
        let key = test_signing_key();
        let from = code_from_identity(&key.verifying_key().to_bytes());
        let to = {
            let other = SigningKey::from_bytes(&[9u8; 32]);
            code_from_identity(&other.verifying_key().to_bytes())
        };
        let static_pub = [42u8; 32];
        let static_sig = sign_static_binding(&key, &static_pub);
        let body = RequestBody {
            v: PROTOCOL_VERSION,
            request_id: new_request_id(),
            from,
            to,
            created_at: now_unix(),
            sender_name: "Test Laptop".into(),
            files: vec![FileMeta {
                name: "hello.txt".into(),
                size: 5,
            }],
            total_size: 5,
            identity_pub: b64_encode(key.verifying_key().as_bytes()),
            static_pub: b64_encode(&static_pub),
            static_sig: b64_encode(&static_sig),
        };
        let envelope = RequestEnvelope::sign(body, &key).unwrap();
        envelope.verify().unwrap();
        assert!(envelope.is_fresh(now_unix()));

        // JSON round trip (exactly what the relay and recipient do).
        let json = serde_json::to_string(&envelope).unwrap();
        let parsed: RequestEnvelope = serde_json::from_str(&json).unwrap();
        parsed.verify().unwrap();

        let mut tampered = envelope.clone();
        tampered.body.files[0].size = 6;
        tampered.body.total_size = 6;
        assert!(tampered.verify().is_err());

        let mut bad_code = envelope.clone();
        bad_code.body.from = "000000".into();
        assert!(bad_code.verify().is_err());
    }

    #[test]
    fn registration_proof_cannot_be_used_for_another_code_or_key() {
        let key = test_signing_key();
        let other_key = SigningKey::from_bytes(&[9u8; 32]);
        let identity_pub = key.verifying_key().to_bytes();
        let static_pub = [42u8; 32];
        let nonce = [5u8; 32];
        let code = code_from_identity(&identity_pub);
        let other_code = if code == "000000" { "zzzzzz" } else { "000000" };
        let sig = b64_encode(
            &key.sign(&registration_signing_bytes(
                &nonce,
                &identity_pub,
                &static_pub,
            ))
            .to_bytes(),
        );
        let identity_b64 = b64_encode(&identity_pub);
        let static_b64 = b64_encode(&static_pub);

        assert_eq!(
            verify_hello(
                &nonce,
                PROTOCOL_VERSION,
                &code,
                &identity_b64,
                &static_b64,
                &sig
            )
            .unwrap(),
            code
        );
        // Same signed proof cannot register a different code…
        assert!(verify_hello(
            &nonce,
            PROTOCOL_VERSION,
            other_code,
            &identity_b64,
            &static_b64,
            &sig
        )
        .is_err());
        // …nor can another identity claim this code with its own key.
        let other_identity_b64 = b64_encode(other_key.verifying_key().as_bytes());
        let other_sig = b64_encode(
            &other_key
                .sign(&registration_signing_bytes(
                    &nonce,
                    &other_key.verifying_key().to_bytes(),
                    &static_pub,
                ))
                .to_bytes(),
        );
        assert!(verify_hello(
            &nonce,
            PROTOCOL_VERSION,
            &code,
            &other_identity_b64,
            &static_b64,
            &other_sig
        )
        .is_err());
        // Different nonce invalidates the proof (no replay).
        assert!(verify_hello(
            &[6u8; 32],
            PROTOCOL_VERSION,
            &code,
            &identity_b64,
            &static_b64,
            &sig
        )
        .is_err());
    }

    #[test]
    fn relay_preamble_round_trip() {
        let token = random_relay_token();
        let encoded = encode_relay_preamble(&token, RelayRole::Responder);
        let (role, decoded) = decode_relay_preamble(&encoded).unwrap();
        assert_eq!(role, RelayRole::Responder);
        assert_eq!(decoded, token);

        let mut corrupt = encoded;
        corrupt[0] = b'X';
        assert!(decode_relay_preamble(&corrupt).is_err());
    }

    #[test]
    fn signaling_messages_round_trip() {
        let msg = ServerMessage::Forward {
            from: "abc123".into(),
            payload: SignalPayload::Decline {
                request_id: new_request_id(),
            },
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: ServerMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            ServerMessage::Forward { from, payload } => {
                assert_eq!(from, "abc123");
                assert!(matches!(payload, SignalPayload::Decline { .. }));
            }
            _ => panic!("wrong variant"),
        }
    }
}
