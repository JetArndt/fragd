use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signer, SigningKey};
use fragd_proto::{
    b64_array, b64_encode, code_from_identity, random_bytes, registration_signing_bytes,
    sign_static_binding, RequestBody, RequestEnvelope, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey as XPublicKey, StaticSecret};

use crate::error::CoreError;

const IDENTITY_FILE: &str = "identity.json";

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    v: u8,
    identity_private: String,
    static_private: String,
}

/// Long-term device identity.
///
/// - An Ed25519 key authenticates the device and derives its public code.
/// - An X25519 key is the Noise static key. Its binding to the Ed25519 identity
///   is signed so peers can verify it during the handshake.
#[derive(Clone)]
pub struct Identity {
    signing: SigningKey,
    identity_public: [u8; 32],
    static_private: [u8; 32],
    static_public: [u8; 32],
    static_binding: [u8; 64],
    code: String,
}

impl Identity {
    pub fn generate() -> Self {
        let identity_private: [u8; 32] = random_bytes();
        let static_private: [u8; 32] = random_bytes();
        Self::from_private(&identity_private, &static_private)
    }

    fn from_private(identity_private: &[u8; 32], static_private: &[u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(identity_private);
        let identity_public = signing.verifying_key().to_bytes();
        let secret = StaticSecret::from(*static_private);
        let static_public = XPublicKey::from(&secret).to_bytes();
        let static_binding = sign_static_binding(&signing, &static_public);
        let code = code_from_identity(&identity_public);
        Self {
            signing,
            identity_public,
            static_private: *static_private,
            static_public,
            static_binding,
            code,
        }
    }

    pub fn load_or_create(data_dir: &Path) -> Result<Self, CoreError> {
        let path = data_dir.join(IDENTITY_FILE);
        if path.exists() {
            return Self::load(&path);
        }
        fs::create_dir_all(data_dir).map_err(|e| {
            CoreError::Config(format!(
                "cannot create data directory '{}': {e}",
                data_dir.display()
            ))
        })?;
        let identity = Self::generate();
        let stored = StoredIdentity {
            v: 1,
            identity_private: b64_encode(&identity.signing.to_bytes()),
            static_private: b64_encode(&identity.static_private),
        };
        let bytes = serde_json::to_vec_pretty(&stored)?;
        let tmp_path = data_dir.join(format!("identity.{}.tmp", std::process::id()));
        write_private_file(&tmp_path, &bytes)?;
        match fs::rename(&tmp_path, &path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Another process created the identity first. Use that one.
                let _ = fs::remove_file(&tmp_path);
                return Self::load(&path);
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(CoreError::Config(format!(
                    "cannot save device identity to '{}': {e}",
                    path.display()
                )));
            }
        }
        Ok(identity)
    }

    fn load(path: &Path) -> Result<Self, CoreError> {
        let bytes = fs::read(path).map_err(|e| {
            CoreError::Config(format!("cannot read identity '{}': {e}", path.display()))
        })?;
        let stored: StoredIdentity = serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::Config(format!("identity file is corrupt: {e}")))?;
        if stored.v != 1 {
            return Err(CoreError::Config(
                "identity file has an unsupported version".to_string(),
            ));
        }
        let identity_private: [u8; 32] =
            b64_array(&stored.identity_private, "identity private key")
                .map_err(CoreError::Config)?;
        let static_private: [u8; 32] =
            b64_array(&stored.static_private, "static private key").map_err(CoreError::Config)?;
        Ok(Self::from_private(&identity_private, &static_private))
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn identity_public_b64(&self) -> String {
        b64_encode(&self.identity_public)
    }

    pub fn static_public_b64(&self) -> String {
        b64_encode(&self.static_public)
    }

    pub fn static_public_bytes(&self) -> [u8; 32] {
        self.static_public
    }

    pub fn static_binding_b64(&self) -> String {
        b64_encode(&self.static_binding)
    }

    pub fn static_private_bytes(&self) -> &[u8; 32] {
        &self.static_private
    }

    pub fn registration_signature(&self, nonce: &[u8]) -> String {
        let bytes = registration_signing_bytes(nonce, &self.identity_public, &self.static_public);
        b64_encode(&self.signing.sign(&bytes).to_bytes())
    }

    pub fn sign_request(&self, body: RequestBody) -> Result<RequestEnvelope, CoreError> {
        RequestEnvelope::sign(body, &self.signing).map_err(CoreError::Protocol)
    }

    /// JSON payload sent inside the Noise handshake to bind the static key to
    /// the long-term identity.
    pub fn handshake_payload(&self, device_name: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "v": PROTOCOL_VERSION,
            "identity_pub": b64_encode(&self.identity_public),
            "static_pub": b64_encode(&self.static_public),
            "static_sig": b64_encode(&self.static_binding),
            "name": device_name,
            "platform": std::env::consts::OS,
        }))
        .unwrap_or_default()
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| CoreError::Config(format!("cannot create '{}': {e}", path.display())))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("FRAGD_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    dirs::data_dir()
        .map(|d| d.join("FRAGD"))
        .unwrap_or_else(|| PathBuf::from(".fragd"))
}

pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("FRAGD")
}

pub fn default_device_name() -> String {
    #[cfg(windows)]
    let candidate = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let candidate = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("HOST").ok());
    candidate
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.chars()
                .filter(|c| !c.is_control())
                .take(48)
                .collect::<String>()
        })
        .unwrap_or_else(|| "FRAGD device".to_string())
}
