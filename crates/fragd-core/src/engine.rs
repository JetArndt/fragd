use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use fragd_proto::{
    b64_array, b64_encode, normalize_code, now_unix, random_relay_token, short_id, Candidate,
    ClientMessage, FileMeta, RelayRole, RelayToken, RequestBody, ServerMessage, SignalPayload,
    MAX_FILES, MAX_FILE_SIZE, MAX_TOTAL_SIZE, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, timeout, Instant as TokioInstant};

use crate::error::CoreError;
use crate::identity::{default_device_name, default_download_dir, Identity};
use crate::transport::{
    local_candidates, noise_initiator, noise_responder, open_relay_stream, receive_files,
    relay_socket_address, safe_file_name, send_files, valid_candidates, PeerInfo, ReceiveGuard,
    SecureChannel, TransferHeader, CONNECT_TIMEOUT, HANDSHAKE_TIMEOUT,
};
use crate::ws::{run_ws_loop, WelcomeInfo, WsEvent};

pub const DEFAULT_SERVER_URL: &str = "ws://127.0.0.1:8787/ws";
const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_DEADLINE: Duration = Duration::from_secs(30);
const MAX_HISTORY: usize = 40;
const MAX_SHORTCUTS: usize = 8;
const SHORTCUTS_FILE: &str = "shortcuts.json";
/// One outgoing transfer request every five seconds, enforced locally and by the relay.
pub const REQUEST_COOLDOWN: Duration = Duration::from_secs(5);
/// A peer may only have this many unaccepted requests queued at once.
const MAX_PENDING_INCOMING: usize = 12;
/// Concurrent Noise handshakes allowed on a temporary direct listener.
const MAX_PENDING_HANDSHAKES: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineConfig {
    pub data_dir: PathBuf,
    pub server_url: String,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub announce_addr: Option<String>,
    #[serde(default)]
    pub default_save_dir: Option<PathBuf>,
    /// Diagnostic / restrictive-network option: skip LAN candidates and use
    /// the encrypted relay path directly. Can be set with FRAGD_FORCE_RELAY=1.
    #[serde(default)]
    pub force_relay: bool,
    /// LAN-only mode (default for desktop and Android): discover an embedded
    /// local relay via UDP broadcast and a LAN subnet scan, or host one
    /// automatically.
    #[serde(default)]
    pub local: bool,
    /// Whether this instance may host the embedded LAN relay when no host is
    /// found. Desktop and CLI hosts are enabled; Android sets this to false so
    /// a phone always joins the relay hosted by a PC on the same network.
    #[serde(default = "default_local_allow_host")]
    pub local_allow_host: bool,
}

fn default_local_allow_host() -> bool {
    true
}

impl EngineConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            server_url: DEFAULT_SERVER_URL.to_string(),
            device_name: None,
            announce_addr: None,
            default_save_dir: None,
            force_relay: false,
            local: false,
            local_allow_host: true,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCommand {
    GetState,
    SendRequest {
        to: String,
        files: Vec<PathBuf>,
    },
    RespondRequest {
        request_id: String,
        accept: bool,
        #[serde(default)]
        save_dir: Option<PathBuf>,
    },
    CancelTransfer {
        transfer_id: String,
    },
    DismissTransfer {
        transfer_id: String,
    },
    UpdateShortcut {
        code: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        font: Option<String>,
    },
    RemoveShortcut {
        code: String,
    },
}

type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// Handle used by native frontends to observe and command the transfer engine.
pub struct EngineHandle {
    cmd_tx: mpsc::UnboundedSender<ActorMsg>,
    snapshot: Arc<RwLock<Value>>,
    join: Option<std::thread::JoinHandle<()>>,
    code: String,
}

impl EngineHandle {
    pub fn spawn(config: EngineConfig, on_change: ChangeCallback) -> Result<Self, CoreError> {
        if !config.local && config.server_url.trim().is_empty() {
            return Err(CoreError::Config("relay URL cannot be empty".into()));
        }
        let identity = Identity::load_or_create(&config.data_dir)?;
        let device_name = crate::transport::sanitize_display_name(
            config
                .device_name
                .as_deref()
                .unwrap_or(&default_device_name()),
        );
        let default_save_dir = config
            .default_save_dir
            .clone()
            .unwrap_or_else(default_download_dir);
        let code = identity.code().to_string();
        let initial_shortcuts = load_shortcuts(&config.data_dir);

        let initial = Snapshot {
            v: PROTOCOL_VERSION,
            seq: 0,
            device: DeviceView {
                code: code.clone(),
                name: device_name.clone(),
                data_dir: config.data_dir.to_string_lossy().to_string(),
                default_save_dir: default_save_dir.to_string_lossy().to_string(),
            },
            connection: ConnectionView {
                state: "connecting".to_string(),
                server_url: config.server_url.clone(),
                relay_host: None,
                relay_port: None,
                error: None,
            },
            transfers: Vec::new(),
            shortcuts: initial_shortcuts.iter().map(Shortcut::view).collect(),
            notice: None,
        };
        let snapshot = Arc::new(RwLock::new(
            serde_json::to_value(&initial).map_err(CoreError::Json)?,
        ));
        let shared_snapshot = snapshot.clone();

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<ActorMsg>();
        let actor_tx = cmd_tx.clone();
        let join = std::thread::Builder::new()
            .name("fragd-core".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        eprintln!("fragd: failed to start async runtime: {e}");
                        return;
                    }
                };
                runtime.block_on(async move {
                    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<WsEvent>();
                    tokio::spawn(run_ws_loop(
                        identity.clone(),
                        config.server_url.clone(),
                        config.local,
                        config.local_allow_host,
                        ws_tx,
                    ));
                    let forward_tx = actor_tx.clone();
                    tokio::spawn(async move {
                        while let Some(event) = ws_rx.recv().await {
                            if forward_tx.send(ActorMsg::Ws(event)).is_err() {
                                break;
                            }
                        }
                    });

                    let mut actor = Actor {
                        identity,
                        device_name,
                        config,
                        default_save_dir,
                        snapshot: shared_snapshot,
                        on_change,
                        tx: actor_tx,
                        seq: 0,
                        notice_seq: 0,
                        notice: None,
                        connection: ConnectionView {
                            state: "connecting".to_string(),
                            server_url: String::new(),
                            relay_host: None,
                            relay_port: None,
                            error: None,
                        },
                        transfers: Vec::new(),
                        shortcuts: initial_shortcuts,
                        last_request_sent: None,
                        inbound_request_times: HashMap::new(),
                        ws_out: None,
                        relay: None,
                    };
                    actor.connection.server_url = actor.config.server_url.clone();
                    actor.run(cmd_rx).await;
                });
            })
            .map_err(|e| CoreError::Config(format!("cannot start engine thread: {e}")))?;

        Ok(Self {
            cmd_tx,
            snapshot,
            join: Some(join),
            code,
        })
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn snapshot(&self) -> Value {
        self.snapshot
            .read()
            .map(|guard| guard.clone())
            .unwrap_or(Value::Null)
    }

    pub fn send(&self, command: UiCommand) -> Result<(), CoreError> {
        self.cmd_tx
            .send(ActorMsg::Ui(command))
            .map_err(|_| CoreError::Message("transfer engine is not running".into()))
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(ActorMsg::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug)]
enum ActorMsg {
    Ui(UiCommand),
    Ws(WsEvent),
    Task(TaskEvent),
    Shutdown,
}

#[derive(Debug)]
enum TaskEvent {
    Route {
        id: String,
        route: Route,
        peer: PeerInfo,
    },
    Progress {
        id: String,
        bytes: u64,
        current_file: Option<String>,
    },
    Completed {
        id: String,
    },
    Cancelled {
        id: String,
    },
    Failed {
        id: String,
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Send,
    Receive,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Direction::Send => "send",
            Direction::Receive => "receive",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferState {
    Waiting,
    Incoming,
    Connecting,
    Transferring,
    Completed,
    Declined,
    Cancelled,
    Failed,
}

impl TransferState {
    fn as_str(self) -> &'static str {
        match self {
            TransferState::Waiting => "waiting",
            TransferState::Incoming => "incoming",
            TransferState::Connecting => "connecting",
            TransferState::Transferring => "transferring",
            TransferState::Completed => "completed",
            TransferState::Declined => "declined",
            TransferState::Cancelled => "cancelled",
            TransferState::Failed => "failed",
        }
    }

    fn is_terminal(self) -> bool {
        matches!(
            self,
            TransferState::Completed
                | TransferState::Declined
                | TransferState::Cancelled
                | TransferState::Failed
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Direct,
    Relay,
}

impl Route {
    fn as_str(self) -> &'static str {
        match self {
            Route::Direct => "direct",
            Route::Relay => "relay",
        }
    }
}

struct Transfer {
    id: String,
    direction: Direction,
    peer_code: String,
    peer_name: String,
    peer_platform: String,
    state: TransferState,
    files: Vec<FileMeta>,
    total_bytes: u64,
    bytes_transferred: u64,
    current_file: Option<String>,
    route: Option<Route>,
    save_dir: Option<PathBuf>,
    default_save_dir: Option<PathBuf>,
    error: Option<String>,
    created_at: u64,
    local_paths: Vec<PathBuf>,
    cancel_tx: Option<watch::Sender<bool>>,
}

#[derive(Serialize, Clone)]
struct DeviceView {
    code: String,
    name: String,
    data_dir: String,
    default_save_dir: String,
}

#[derive(Serialize, Clone)]
struct ConnectionView {
    state: String,
    server_url: String,
    relay_host: Option<String>,
    relay_port: Option<u16>,
    error: Option<String>,
}

#[derive(Serialize, Clone)]
struct NoticeView {
    seq: u64,
    level: String,
    message: String,
}

const CARD_COLORS: [&str; 12] = [
    "#7b8a45", "#5c8db3", "#9c5f4f", "#7a5fa0", "#3f8f82", "#a8793f", "#9a5570", "#4f6fa8",
    "#5f8a5a", "#8a6a52", "#4d8a9c", "#8c5f8f",
];
const CARD_FONTS: [&str; 8] = [
    "inter",
    "segoe",
    "georgia",
    "times",
    "verdana",
    "courier",
    "trebuchet",
    "comic",
];

fn random_card_color() -> String {
    let index = (rand::random::<u32>() as usize) % CARD_COLORS.len();
    CARD_COLORS[index].to_string()
}

fn is_valid_card_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn normalize_card_font(value: &str) -> String {
    let font = value.trim().to_ascii_lowercase();
    if CARD_FONTS.contains(&font.as_str()) {
        font
    } else {
        "inter".to_string()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Shortcut {
    code: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    color: String,
    #[serde(default)]
    font: String,
    #[serde(default)]
    last_used: u64,
}

#[derive(Serialize, Clone)]
struct ShortcutView {
    code: String,
    name: String,
    platform: String,
    color: String,
    font: String,
    last_used: u64,
}

fn clean_shortcut_name(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
    cleaned.trim().to_string()
}

fn normalize_shortcuts(mut list: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut seen = std::collections::HashSet::new();
    list.retain_mut(|shortcut| {
        let Ok(code) = normalize_code(&shortcut.code) else {
            return false;
        };
        shortcut.code = code;
        let clean = clean_shortcut_name(&shortcut.name);
        shortcut.name = if clean == shortcut.code {
            String::new()
        } else {
            clean
        };
        shortcut.platform = crate::transport::sanitize_platform(&shortcut.platform);
        if !is_valid_card_color(&shortcut.color) {
            shortcut.color = random_card_color();
        }
        shortcut.font = normalize_card_font(&shortcut.font);
        seen.insert(shortcut.code.clone())
    });
    list.sort_by(|a, b| {
        b.last_used
            .cmp(&a.last_used)
            .then_with(|| a.code.cmp(&b.code))
    });
    list.truncate(MAX_SHORTCUTS);
    list
}

fn load_shortcuts(data_dir: &std::path::Path) -> Vec<Shortcut> {
    match std::fs::read(data_dir.join(SHORTCUTS_FILE)) {
        Ok(bytes) => match serde_json::from_slice::<Vec<Shortcut>>(&bytes) {
            Ok(list) => {
                let normalized = normalize_shortcuts(list);
                // Persist generated colors/fonts so a card keeps its random color.
                save_shortcuts(data_dir, &normalized);
                normalized
            }
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    }
}

fn save_shortcuts(data_dir: &std::path::Path, shortcuts: &[Shortcut]) {
    if let Ok(bytes) = serde_json::to_vec_pretty(shortcuts) {
        let _ = std::fs::write(data_dir.join(SHORTCUTS_FILE), bytes);
    }
}

impl Shortcut {
    fn view(&self) -> ShortcutView {
        let display_name = if self.name.is_empty() {
            self.code.clone()
        } else {
            self.name.clone()
        };
        ShortcutView {
            code: self.code.clone(),
            name: display_name,
            platform: self.platform.clone(),
            color: self.color.clone(),
            font: self.font.clone(),
            last_used: self.last_used,
        }
    }
}

#[derive(Serialize, Clone)]
struct TransferView {
    id: String,
    direction: &'static str,
    peer_code: String,
    peer_name: String,
    peer_platform: String,
    state: &'static str,
    files: Vec<FileMeta>,
    total_bytes: u64,
    bytes_transferred: u64,
    current_file: Option<String>,
    route: Option<&'static str>,
    save_dir: Option<String>,
    default_save_dir: Option<String>,
    error: Option<String>,
    created_at: u64,
}

#[derive(Serialize)]
struct Snapshot {
    v: u8,
    seq: u64,
    device: DeviceView,
    connection: ConnectionView,
    transfers: Vec<TransferView>,
    shortcuts: Vec<ShortcutView>,
    notice: Option<NoticeView>,
}

impl Transfer {
    fn view(&self) -> TransferView {
        TransferView {
            id: self.id.clone(),
            direction: self.direction.as_str(),
            peer_code: self.peer_code.clone(),
            peer_name: self.peer_name.clone(),
            peer_platform: self.peer_platform.clone(),
            state: self.state.as_str(),
            files: self.files.clone(),
            total_bytes: self.total_bytes,
            bytes_transferred: self.bytes_transferred,
            current_file: self.current_file.clone(),
            route: self.route.map(Route::as_str),
            save_dir: self
                .save_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            default_save_dir: self
                .default_save_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            error: self.error.clone(),
            created_at: self.created_at,
        }
    }
}

struct Actor {
    identity: Identity,
    device_name: String,
    config: EngineConfig,
    default_save_dir: PathBuf,
    snapshot: Arc<RwLock<Value>>,
    on_change: ChangeCallback,
    tx: mpsc::UnboundedSender<ActorMsg>,
    seq: u64,
    notice_seq: u64,
    notice: Option<NoticeView>,
    connection: ConnectionView,
    transfers: Vec<Transfer>,
    shortcuts: Vec<Shortcut>,
    last_request_sent: Option<Instant>,
    inbound_request_times: HashMap<String, Instant>,
    ws_out: Option<mpsc::UnboundedSender<ClientMessage>>,
    relay: Option<(String, u16)>,
}

impl Actor {
    async fn run(&mut self, mut rx: mpsc::UnboundedReceiver<ActorMsg>) {
        while let Some(message) = rx.recv().await {
            match message {
                ActorMsg::Ui(UiCommand::GetState) => self.publish(),
                ActorMsg::Ui(command) => self.handle_ui(command).await,
                ActorMsg::Ws(event) => self.handle_ws(event),
                ActorMsg::Task(event) => self.handle_task(event),
                ActorMsg::Shutdown => break,
            }
        }
    }

    fn publish(&mut self) {
        self.seq += 1;
        let snapshot = Snapshot {
            v: PROTOCOL_VERSION,
            seq: self.seq,
            device: DeviceView {
                code: self.identity.code().to_string(),
                name: self.device_name.clone(),
                data_dir: self.config.data_dir.to_string_lossy().to_string(),
                default_save_dir: self.default_save_dir.to_string_lossy().to_string(),
            },
            connection: self.connection.clone(),
            transfers: self.transfers.iter().map(Transfer::view).collect(),
            shortcuts: self.shortcuts.iter().map(Shortcut::view).collect(),
            notice: self.notice.clone(),
        };
        if let Ok(value) = serde_json::to_value(&snapshot) {
            if let Ok(mut guard) = self.snapshot.write() {
                *guard = value;
            }
            (self.on_change)();
        }
    }

    fn notice(&mut self, level: &str, message: impl Into<String>) {
        self.notice_seq += 1;
        self.notice = Some(NoticeView {
            seq: self.notice_seq,
            level: level.to_string(),
            message: message.into(),
        });
        self.publish();
    }

    fn forward(&self, to: &str, payload: SignalPayload) -> bool {
        match &self.ws_out {
            Some(out) => out
                .send(ClientMessage::Forward {
                    to: to.to_string(),
                    payload,
                })
                .is_ok(),
            None => false,
        }
    }

    fn find_index(&self, id: &str) -> Option<usize> {
        self.transfers.iter().position(|t| t.id == id)
    }

    fn prune_history(&mut self) {
        loop {
            let terminal = self
                .transfers
                .iter()
                .filter(|t| t.state.is_terminal())
                .count();
            if terminal < MAX_HISTORY {
                break;
            }
            if let Some(pos) = self.transfers.iter().position(|t| t.state.is_terminal()) {
                self.transfers.remove(pos);
            } else {
                break;
            }
        }
    }

    /// Remember a PC card for a completed transfer (most recently used first).
    /// Returns true if the list changed and should be saved by the caller.
    fn sync_shortcut(&mut self, code: &str, name: Option<&str>, platform: Option<&str>) -> bool {
        let Ok(code) = normalize_code(code) else {
            return false;
        };
        let now = now_unix();
        let clean_name = name
            .map(clean_shortcut_name)
            .filter(|value| !value.is_empty() && value != &code);
        let clean_platform = platform
            .map(crate::transport::sanitize_platform)
            .unwrap_or_default();
        let mut changed = false;
        if let Some(existing) = self.shortcuts.iter_mut().find(|item| item.code == code) {
            if existing.last_used != now {
                existing.last_used = now;
                changed = true;
            }
            if let Some(value) = clean_name {
                if existing.name != value {
                    existing.name = value;
                    changed = true;
                }
            }
            if !clean_platform.is_empty() && existing.platform != clean_platform {
                existing.platform = clean_platform;
                changed = true;
            }
        } else {
            self.shortcuts.push(Shortcut {
                code: code.clone(),
                name: clean_name.unwrap_or_default(),
                platform: clean_platform,
                color: random_card_color(),
                font: "inter".to_string(),
                last_used: now,
            });
            changed = true;
        }
        let before: Vec<String> = self
            .shortcuts
            .iter()
            .map(|item| item.code.clone())
            .collect();
        self.shortcuts = normalize_shortcuts(std::mem::take(&mut self.shortcuts));
        let after: Vec<String> = self
            .shortcuts
            .iter()
            .map(|item| item.code.clone())
            .collect();
        let changed = changed || before != after;
        if changed {
            save_shortcuts(&self.config.data_dir, &self.shortcuts);
        }
        changed
    }

    fn update_shortcut(
        &mut self,
        code: String,
        name: Option<String>,
        color: Option<String>,
        font: Option<String>,
    ) {
        let Ok(code) = normalize_code(&code) else {
            return;
        };
        let Some(item) = self.shortcuts.iter_mut().find(|item| item.code == code) else {
            return;
        };
        let mut changed = false;
        if let Some(value) = name {
            let clean = clean_shortcut_name(&value);
            let value = if clean == code { String::new() } else { clean };
            if item.name != value {
                item.name = value;
                changed = true;
            }
        }
        if let Some(value) = color {
            let value = value.trim().to_ascii_lowercase();
            if is_valid_card_color(&value) && item.color != value {
                item.color = value;
                changed = true;
            }
        }
        if let Some(value) = font {
            let value = normalize_card_font(&value);
            if item.font != value {
                item.font = value;
                changed = true;
            }
        }
        if changed {
            save_shortcuts(&self.config.data_dir, &self.shortcuts);
            self.publish();
        }
    }

    fn remove_shortcut(&mut self, code: String) {
        let Ok(code) = normalize_code(&code) else {
            return;
        };
        let before = self.shortcuts.len();
        self.shortcuts.retain(|item| item.code != code);
        if self.shortcuts.len() != before {
            save_shortcuts(&self.config.data_dir, &self.shortcuts);
            self.publish();
        }
    }

    fn mark_cancelled(&mut self, index: usize) -> bool {
        let transfer = &mut self.transfers[index];
        if transfer.state.is_terminal() || transfer.state == TransferState::Declined {
            return false;
        }
        let was_active = matches!(
            transfer.state,
            TransferState::Connecting | TransferState::Transferring
        );
        transfer.state = TransferState::Cancelled;
        transfer.current_file = None;
        if let Some(cancel) = transfer.cancel_tx.take() {
            let _ = cancel.send(true);
            let _ = was_active;
        }
        true
    }

    async fn handle_ui(&mut self, command: UiCommand) {
        match command {
            UiCommand::GetState => {}
            UiCommand::SendRequest { to, files } => self.ui_send_request(to, files).await,
            UiCommand::RespondRequest {
                request_id,
                accept,
                save_dir,
            } => self.ui_respond(request_id, accept, save_dir).await,
            UiCommand::CancelTransfer { transfer_id } => self.ui_cancel(transfer_id),
            UiCommand::DismissTransfer { transfer_id } => self.ui_dismiss(transfer_id),
            UiCommand::UpdateShortcut {
                code,
                name,
                color,
                font,
            } => self.update_shortcut(code, name, color, font),
            UiCommand::RemoveShortcut { code } => self.remove_shortcut(code),
        }
    }

    fn ui_dismiss(&mut self, id: String) {
        if let Some(index) = self.find_index(&id) {
            if self.transfers[index].state.is_terminal() {
                self.transfers.remove(index);
                self.publish();
            }
        }
    }

    fn ui_cancel(&mut self, id: String) {
        let Some(index) = self.find_index(&id) else {
            return;
        };
        let (peer, pending_outgoing) = {
            let t = &self.transfers[index];
            (
                t.peer_code.clone(),
                t.direction == Direction::Send && t.state == TransferState::Waiting,
            )
        };
        if !self.mark_cancelled(index) {
            return;
        }
        let _ = pending_outgoing;
        let _ = self.forward(
            &peer,
            SignalPayload::Cancel {
                request_id: id,
                reason: Some("Cancelled by peer".to_string()),
            },
        );
        self.publish();
    }

    async fn ui_send_request(&mut self, to: String, raw_paths: Vec<PathBuf>) {
        let to = match normalize_code(&to) {
            Ok(code) => code,
            Err(e) => return self.notice("error", e),
        };
        if to == self.identity.code() {
            return self.notice("error", "You cannot send a transfer to this device.");
        }
        if self.ws_out.is_none() {
            return self.notice(
                "error",
                "You are offline. Wait until FRAGD is connected to the relay.",
            );
        }
        if raw_paths.is_empty() {
            return self.notice("error", "Choose at least one file to send.");
        }
        if raw_paths.len() > MAX_FILES {
            return self.notice(
                "error",
                format!("A transfer can contain at most {MAX_FILES} files."),
            );
        }
        if let Some(last) = self.last_request_sent {
            let elapsed = last.elapsed();
            if elapsed < REQUEST_COOLDOWN {
                let remaining = (REQUEST_COOLDOWN - elapsed).as_secs_f64().ceil().max(1.0) as u64;
                return self.notice(
                    "error",
                    format!("Please wait {remaining}s before sending another request."),
                );
            }
        }

        let mut files = Vec::with_capacity(raw_paths.len());
        let mut paths = Vec::with_capacity(raw_paths.len());
        let mut total: u64 = 0;
        for raw in raw_paths {
            let canonical = match tokio::fs::canonicalize(&raw).await {
                Ok(path) => path,
                Err(e) => {
                    return self.notice(
                        "error",
                        format!("Cannot open '{}': {}", raw.display(), e.kind()),
                    )
                }
            };
            let metadata = match tokio::fs::metadata(&canonical).await {
                Ok(meta) => meta,
                Err(e) => {
                    return self.notice(
                        "error",
                        format!("Cannot inspect '{}': {}", raw.display(), e.kind()),
                    )
                }
            };
            if !metadata.is_file() {
                return self.notice(
                    "error",
                    format!("'{}' is not a regular file.", raw.display()),
                );
            }
            let size = metadata.len();
            if size > MAX_FILE_SIZE {
                return self.notice(
                    "error",
                    format!("'{}' is too large to send.", raw.display()),
                );
            }
            total = match total.checked_add(size) {
                Some(value) if value <= MAX_TOTAL_SIZE => value,
                _ => return self.notice("error", "This transfer is too large."),
            };
            let original_name = raw
                .file_name()
                .or_else(|| canonical.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            files.push(FileMeta {
                name: safe_file_name(&original_name),
                size,
            });
            paths.push(canonical);
        }

        let request_id = fragd_proto::new_request_id();
        let created_at = now_unix();
        let body = RequestBody {
            v: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            from: self.identity.code().to_string(),
            to: to.clone(),
            created_at,
            sender_name: self.device_name.clone(),
            files: files.clone(),
            total_size: total,
            identity_pub: self.identity.identity_public_b64(),
            static_pub: self.identity.static_public_b64(),
            static_sig: self.identity.static_binding_b64(),
        };
        let envelope = match self.identity.sign_request(body) {
            Ok(envelope) => envelope,
            Err(e) => return self.notice("error", format!("Could not sign request: {e}")),
        };

        self.prune_history();
        self.transfers.push(Transfer {
            id: request_id.clone(),
            direction: Direction::Send,
            peer_code: to.clone(),
            peer_name: to.clone(),
            peer_platform: String::new(),
            state: TransferState::Waiting,
            files,
            total_bytes: total,
            bytes_transferred: 0,
            current_file: None,
            route: None,
            save_dir: None,
            default_save_dir: None,
            error: None,
            created_at,
            local_paths: paths,
            cancel_tx: None,
        });

        let sent = self.forward(&to, SignalPayload::Request { envelope });
        if !sent {
            if let Some(t) = self.transfers.iter_mut().find(|t| t.id == request_id) {
                t.state = TransferState::Failed;
                t.error = Some("Not connected to relay.".to_string());
            }
            return self.notice("error", "Not connected to relay. Request was not sent.");
        }
        self.last_request_sent = Some(Instant::now());
        self.publish();
    }

    async fn ui_respond(&mut self, request_id: String, accept: bool, save_dir: Option<PathBuf>) {
        let Some(index) = self.find_index(&request_id) else {
            return self.notice("error", "That transfer request no longer exists.");
        };
        {
            let t = &self.transfers[index];
            if t.direction != Direction::Receive || t.state != TransferState::Incoming {
                return self.notice("error", "That transfer request is no longer pending.");
            }
        }

        let peer_code = self.transfers[index].peer_code.clone();
        if !accept {
            self.transfers[index].state = TransferState::Declined;
            let sent = self.forward(&peer_code, SignalPayload::Decline { request_id });
            if !sent {
                return self.notice("info", "Request declined. The sender is no longer online.");
            }
            return self.publish();
        }

        let target_dir = match &save_dir {
            Some(dir) => {
                if !dir.is_absolute() {
                    return self.notice("error", "Choose an absolute destination folder.");
                }
                match tokio::fs::metadata(dir).await {
                    Ok(meta) if meta.is_dir() => dir.clone(),
                    _ => {
                        return self
                            .notice("error", "The selected destination folder does not exist.")
                    }
                }
            }
            None => self.transfers[index]
                .default_save_dir
                .clone()
                .unwrap_or_else(|| self.default_save_dir.clone()),
        };

        if self.ws_out.is_none() {
            return self.notice("error", "You are offline. Reconnect before accepting.");
        }
        let Some((relay_host, relay_port)) = self.relay.clone() else {
            return self.notice(
                "error",
                "Relay details are unavailable. Reconnect and try again.",
            );
        };

        let listener = match TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await {
            Ok(listener) => listener,
            Err(e) => {
                return self.notice(
                    "error",
                    format!("Cannot open a direct connection port: {e}"),
                )
            }
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(e) => return self.notice("error", format!("Cannot read listener address: {e}")),
        };
        let candidates = local_candidates(port, self.config.announce_addr.as_deref());
        let token = random_relay_token();
        let payload = SignalPayload::Accept {
            request_id: request_id.clone(),
            candidates,
            relay_token: b64_encode(&token),
        };
        if !self.forward(&peer_code, payload) {
            return self.notice(
                "error",
                "Not connected to relay. Could not accept the request.",
            );
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let task = {
            let t = &mut self.transfers[index];
            t.state = TransferState::Connecting;
            t.save_dir = Some(target_dir.clone());
            t.cancel_tx = Some(cancel_tx);
            IncomingTask {
                id: t.id.clone(),
                identity: self.identity.clone(),
                device_name: self.device_name.clone(),
                listener,
                relay_host,
                relay_port,
                relay_token: token,
                expected_sender: t.peer_code.clone(),
                expected_files: t.files.clone(),
                expected_total: t.total_bytes,
                target_dir,
                cancel_rx,
                events: self.tx.clone(),
            }
        };
        tokio::spawn(run_incoming_task(task));
        self.publish();
    }

    fn handle_ws(&mut self, event: WsEvent) {
        match event {
            WsEvent::Connecting => {
                self.ws_out = None;
                self.relay = None;
                let changed =
                    self.connection.state != "connecting" || self.connection.error.is_some();
                self.connection.state = "connecting".to_string();
                self.connection.relay_host = None;
                self.connection.relay_port = None;
                self.connection.error = None;
                if changed {
                    self.publish();
                }
            }
            WsEvent::Up { welcome, out } => {
                self.apply_welcome(&welcome, out);
            }
            WsEvent::Down { error } => self.handle_ws_down(error),
            WsEvent::Message(message) => self.handle_server_message(message),
        }
    }

    fn apply_welcome(&mut self, welcome: &WelcomeInfo, out: mpsc::UnboundedSender<ClientMessage>) {
        self.ws_out = Some(out);
        self.relay = Some((welcome.relay_host.clone(), welcome.relay_port));
        self.connection.state = "online".to_string();
        self.connection.relay_host = Some(welcome.relay_host.clone());
        self.connection.relay_port = Some(welcome.relay_port);
        self.connection.error = None;
        self.publish();
    }

    fn handle_ws_down(&mut self, error: Option<String>) {
        self.ws_out = None;
        self.relay = None;
        self.connection.state = "offline".to_string();
        self.connection.relay_host = None;
        self.connection.relay_port = None;
        self.connection.error = Some(error.unwrap_or_else(|| "Relay connection lost.".to_string()));
        for transfer in &mut self.transfers {
            match (transfer.direction, transfer.state) {
                (Direction::Send, TransferState::Waiting) => {
                    transfer.state = TransferState::Failed;
                    transfer.error = Some(
                        "Relay connection was lost before the request was answered.".to_string(),
                    );
                }
                (Direction::Receive, TransferState::Incoming) => {
                    transfer.state = TransferState::Failed;
                    transfer.error =
                        Some("Relay connection was lost before the transfer started.".to_string());
                }
                _ => {}
            }
        }
        self.publish();
    }

    fn handle_server_message(&mut self, message: ServerMessage) {
        match message {
            ServerMessage::Forward { from, payload } => self.handle_signal(from, payload),
            ServerMessage::Error {
                code,
                message,
                request_id,
            } => self.handle_server_error(code, message, request_id),
            ServerMessage::Pong
            | ServerMessage::Challenge { .. }
            | ServerMessage::Welcome { .. } => {}
        }
    }

    fn handle_server_error(&mut self, code: String, message: String, request_id: Option<String>) {
        let Some(id) = request_id else {
            return self.notice("error", format!("Relay error: {message}"));
        };
        let Some(index) = self.find_index(&id) else {
            return;
        };
        let (direction, state, peer) = {
            let t = &self.transfers[index];
            (t.direction, t.state, t.peer_code.clone())
        };
        let mapped = if code == "offline" {
            format!("Device {peer} is offline.")
        } else {
            message
        };
        match (direction, state) {
            (Direction::Send, TransferState::Waiting) => {
                let t = &mut self.transfers[index];
                t.state = TransferState::Failed;
                t.error = Some(mapped);
                self.publish();
            }
            (Direction::Receive, TransferState::Incoming) => {
                let t = &mut self.transfers[index];
                t.state = TransferState::Failed;
                t.error = Some(mapped);
                self.publish();
            }
            (Direction::Receive, TransferState::Connecting) => {
                self.mark_failed_and_cancel(index, mapped);
                self.publish();
            }
            _ => {}
        }
    }

    fn mark_failed_and_cancel(&mut self, index: usize, error: String) {
        let t = &mut self.transfers[index];
        if t.state.is_terminal() {
            return;
        }
        t.state = TransferState::Failed;
        t.error = Some(error);
        t.current_file = None;
        if let Some(cancel) = t.cancel_tx.take() {
            let _ = cancel.send(true);
        }
    }

    fn handle_signal(&mut self, from: String, payload: SignalPayload) {
        match payload {
            SignalPayload::Request { envelope } => self.handle_incoming_request(from, envelope),
            SignalPayload::Accept {
                request_id,
                candidates,
                relay_token,
            } => self.handle_accept(from, request_id, candidates, relay_token),
            SignalPayload::Decline { request_id } => self.handle_decline(from, request_id),
            SignalPayload::Cancel { request_id, .. } => self.handle_remote_cancel(from, request_id),
        }
    }

    fn handle_incoming_request(&mut self, from: String, envelope: fragd_proto::RequestEnvelope) {
        if envelope.verify().is_err() {
            return self.notice(
                "error",
                "Ignored an invalid or unauthenticated transfer request.",
            );
        }
        let body = &envelope.body;
        if body.to != self.identity.code() || body.from != from {
            return;
        }
        if self.find_index(&body.request_id).is_some() {
            return;
        }
        if !envelope.is_fresh(now_unix()) {
            let _ = self.forward(
                &from,
                SignalPayload::Cancel {
                    request_id: body.request_id.clone(),
                    reason: Some("Request expired".to_string()),
                },
            );
            return self.notice("info", "Ignored an expired transfer request.");
        }

        // Defence in depth beyond the relay limiter: one unaccepted request per
        // peer every five seconds and a hard cap on pending incoming requests.
        let now = Instant::now();
        let pending_incoming = self
            .transfers
            .iter()
            .filter(|t| t.direction == Direction::Receive && t.state == TransferState::Incoming)
            .count();
        let peer_rate_limited = self
            .inbound_request_times
            .get(&from)
            .map(|last| now.duration_since(*last) < REQUEST_COOLDOWN)
            .unwrap_or(false);
        if pending_incoming >= MAX_PENDING_INCOMING || peer_rate_limited {
            self.inbound_request_times
                .retain(|_, last| now.duration_since(*last) < Duration::from_secs(60));
            let _ = self.forward(
                &from,
                SignalPayload::Cancel {
                    request_id: body.request_id.clone(),
                    reason: Some("Rate limited".to_string()),
                },
            );
            return;
        }
        self.inbound_request_times.insert(from.clone(), now);
        if self.inbound_request_times.len() > 256 {
            self.inbound_request_times
                .retain(|_, last| now.duration_since(*last) < Duration::from_secs(60));
        }

        let default_dir =
            self.default_save_dir
                .join(format!("{}-{}", body.from, short_id(&body.request_id)));
        let sender_name = crate::transport::sanitize_display_name(&body.sender_name);
        self.prune_history();
        self.transfers.push(Transfer {
            id: body.request_id.clone(),
            direction: Direction::Receive,
            peer_code: body.from.clone(),
            peer_name: sender_name.clone(),
            peer_platform: String::new(),
            state: TransferState::Incoming,
            files: body.files.clone(),
            total_bytes: body.total_size,
            bytes_transferred: 0,
            current_file: None,
            route: None,
            save_dir: None,
            default_save_dir: Some(default_dir),
            error: None,
            created_at: body.created_at,
            local_paths: Vec::new(),
            cancel_tx: None,
        });
        self.publish();
    }

    fn handle_accept(
        &mut self,
        from: String,
        request_id: String,
        candidates: Vec<Candidate>,
        relay_token: String,
    ) {
        let Some(index) = self.find_index(&request_id) else {
            return;
        };
        {
            let t = &self.transfers[index];
            if t.direction != Direction::Send
                || t.state != TransferState::Waiting
                || t.peer_code != from
            {
                return;
            }
        }
        if !valid_candidates(&candidates) {
            return self.notice("error", format!("{from} sent an invalid connection offer."));
        }
        let token: RelayToken = match b64_array(&relay_token, "relay token") {
            Ok(token) => token,
            Err(_) => return self.notice("error", format!("{from} sent an invalid relay token.")),
        };
        let Some((relay_host, relay_port)) = self.relay.clone() else {
            return self.notice("error", "Relay details are unavailable.");
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let task = {
            let t = &mut self.transfers[index];
            t.state = TransferState::Connecting;
            t.cancel_tx = Some(cancel_tx);
            OutgoingTask {
                id: t.id.clone(),
                identity: self.identity.clone(),
                device_name: self.device_name.clone(),
                target_code: t.peer_code.clone(),
                request_id: t.id.clone(),
                files: t.files.clone(),
                paths: t.local_paths.clone(),
                total_bytes: t.total_bytes,
                candidates,
                relay_host,
                relay_port,
                relay_token: token,
                force_relay: self.config.force_relay,
                cancel_rx,
                events: self.tx.clone(),
            }
        };
        tokio::spawn(run_outgoing_task(task));
        self.publish();
    }

    fn handle_decline(&mut self, from: String, request_id: String) {
        let Some(index) = self.find_index(&request_id) else {
            return;
        };
        let t = &mut self.transfers[index];
        if t.direction == Direction::Send
            && t.state == TransferState::Waiting
            && t.peer_code == from
        {
            t.state = TransferState::Declined;
            t.error = Some(format!("{from} declined the request."));
            self.publish();
        }
    }

    fn handle_remote_cancel(&mut self, from: String, request_id: String) {
        let Some(index) = self.find_index(&request_id) else {
            return;
        };
        let matches_peer = self.transfers[index].peer_code == from;
        if !matches_peer {
            return;
        }
        if self.mark_cancelled(index) {
            self.publish();
        }
    }

    fn handle_task(&mut self, event: TaskEvent) {
        match event {
            TaskEvent::Route { id, route, peer } => {
                if let Some(index) = self.find_index(&id) {
                    let t = &mut self.transfers[index];
                    if t.state == TransferState::Connecting {
                        t.state = TransferState::Transferring;
                        t.route = Some(route);
                        t.peer_name = peer.name.clone();
                        t.peer_platform = peer.platform.clone();
                        self.publish();
                    }
                }
            }
            TaskEvent::Progress {
                id,
                bytes,
                current_file,
            } => {
                if let Some(index) = self.find_index(&id) {
                    let t = &mut self.transfers[index];
                    if t.state == TransferState::Transferring {
                        t.bytes_transferred = bytes.min(t.total_bytes);
                        t.current_file = current_file;
                        self.publish();
                    }
                }
            }
            TaskEvent::Completed { id } => {
                if let Some(index) = self.find_index(&id) {
                    let t = &mut self.transfers[index];
                    if matches!(
                        t.state,
                        TransferState::Connecting | TransferState::Transferring
                    ) {
                        t.state = TransferState::Completed;
                        t.bytes_transferred = t.total_bytes;
                        t.current_file = None;
                        t.cancel_tx = None;
                        t.error = None;
                        let code = t.peer_code.clone();
                        let name = t.peer_name.clone();
                        let platform = t.peer_platform.clone();
                        self.sync_shortcut(&code, Some(&name), Some(&platform));
                        self.publish();
                    }
                }
            }
            TaskEvent::Cancelled { id } => {
                let mut changed = false;
                if let Some(index) = self.find_index(&id) {
                    let t = &mut self.transfers[index];
                    let had_cancel = t.cancel_tx.take().is_some();
                    if !t.state.is_terminal() {
                        t.state = TransferState::Cancelled;
                        t.current_file = None;
                        changed = true;
                    }
                    if had_cancel {
                        changed = true;
                    }
                }
                if changed {
                    self.publish();
                }
            }
            TaskEvent::Failed { id, error } => {
                if let Some(index) = self.find_index(&id) {
                    let t = &mut self.transfers[index];
                    if !t.state.is_terminal() {
                        t.state = TransferState::Failed;
                        t.error = Some(error);
                        t.current_file = None;
                        t.cancel_tx = None;
                        self.publish();
                    }
                }
            }
        }
    }
}

struct IncomingTask {
    id: String,
    identity: Identity,
    device_name: String,
    listener: TcpListener,
    relay_host: String,
    relay_port: u16,
    relay_token: RelayToken,
    expected_sender: String,
    expected_files: Vec<FileMeta>,
    expected_total: u64,
    target_dir: PathBuf,
    cancel_rx: watch::Receiver<bool>,
    events: mpsc::UnboundedSender<ActorMsg>,
}

struct OutgoingTask {
    id: String,
    identity: Identity,
    device_name: String,
    target_code: String,
    request_id: String,
    files: Vec<FileMeta>,
    paths: Vec<PathBuf>,
    total_bytes: u64,
    candidates: Vec<Candidate>,
    relay_host: String,
    relay_port: u16,
    relay_token: RelayToken,
    force_relay: bool,
    cancel_rx: watch::Receiver<bool>,
    events: mpsc::UnboundedSender<ActorMsg>,
}

#[allow(clippy::large_enum_variant)]
enum CandidateMsg {
    Ready {
        channel: SecureChannel,
        peer: PeerInfo,
        route: Route,
    },
    DirectFailed(String),
    RelayFailed(String),
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        if *rx.borrow() {
            return;
        }
    }
}

fn send_event(events: &mpsc::UnboundedSender<ActorMsg>, event: TaskEvent) {
    let _ = events.send(ActorMsg::Task(event));
}

fn friendly_error(error: &CoreError) -> String {
    match error {
        CoreError::Cancelled => "Transfer cancelled.".to_string(),
        CoreError::Io(io) => match io.kind() {
            std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe => "The connection was interrupted.".to_string(),
            _ => error.safe_message(),
        },
        _ => error.safe_message(),
    }
}

fn emit_outcome(events: &mpsc::UnboundedSender<ActorMsg>, id: &str, result: Result<(), CoreError>) {
    match result {
        Ok(()) => send_event(events, TaskEvent::Completed { id: id.to_string() }),
        Err(error) if error.is_cancelled() => {
            send_event(events, TaskEvent::Cancelled { id: id.to_string() })
        }
        Err(error) => send_event(
            events,
            TaskEvent::Failed {
                id: id.to_string(),
                error: friendly_error(&error),
            },
        ),
    }
}

async fn accept_direct_loop(
    listener: TcpListener,
    identity: Identity,
    device_name: String,
    expected_sender: String,
    candidates: mpsc::UnboundedSender<CandidateMsg>,
    handshake_slots: Arc<Semaphore>,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                // Bound concurrent handshakes so a flood of LAN connections
                // cannot spawn unbounded tasks during the accept window.
                let Ok(permit) = handshake_slots.clone().try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let identity = identity.clone();
                let device_name = device_name.clone();
                let expected_sender = expected_sender.clone();
                let candidates = candidates.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let result = timeout(
                        HANDSHAKE_TIMEOUT,
                        noise_responder(stream, &identity, &expected_sender, &device_name),
                    )
                    .await;
                    if let Ok(Ok((channel, peer))) = result {
                        let _ = candidates.send(CandidateMsg::Ready {
                            channel,
                            peer,
                            route: Route::Direct,
                        });
                    }
                    // Failed direct attempts are usually port scanners or a
                    // peer that chose its relay path; silently ignore them.
                });
            }
            Err(e) => {
                let _ = candidates.send(CandidateMsg::DirectFailed(format!(
                    "LAN listener stopped: {e}"
                )));
                break;
            }
        }
    }
}

async fn run_incoming_task(task: IncomingTask) {
    let IncomingTask {
        id,
        identity,
        device_name,
        listener,
        relay_host,
        relay_port,
        relay_token,
        expected_sender,
        expected_files,
        expected_total,
        target_dir,
        mut cancel_rx,
        events,
    } = task;

    // Phase 1: race the LAN listener against the relay path and take the
    // first mutually authenticated channel.
    let connect = async {
        let (candidate_tx, mut candidate_rx) = mpsc::unbounded_channel::<CandidateMsg>();
        let handshake_slots = Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES));

        let direct_handle = tokio::spawn(accept_direct_loop(
            listener,
            identity.clone(),
            device_name.clone(),
            expected_sender.clone(),
            candidate_tx.clone(),
            handshake_slots,
        ));
        let relay_handle = {
            let identity = identity.clone();
            let device_name = device_name.clone();
            let expected_sender = expected_sender.clone();
            let relay_host = relay_host.clone();
            let candidate_tx = candidate_tx.clone();
            tokio::spawn(async move {
                let attempt = async {
                    let stream = open_relay_stream(
                        &relay_host,
                        relay_port,
                        &relay_token,
                        RelayRole::Responder,
                    )
                    .await?;
                    let (channel, peer) = timeout(
                        RELAY_HANDSHAKE_TIMEOUT,
                        noise_responder(stream, &identity, &expected_sender, &device_name),
                    )
                    .await
                    .map_err(|_| CoreError::Message("Relay handshake timed out.".to_string()))??;
                    Ok::<_, CoreError>((channel, peer))
                }
                .await;
                let message = match attempt {
                    Ok((channel, peer)) => CandidateMsg::Ready {
                        channel,
                        peer,
                        route: Route::Relay,
                    },
                    Err(e) => CandidateMsg::RelayFailed(friendly_error(&e)),
                };
                let _ = candidate_tx.send(message);
            })
        };
        let _abort_direct = AbortOnDrop(direct_handle);
        let _abort_relay = AbortOnDrop(relay_handle);
        drop(candidate_tx);

        let hard_deadline = TokioInstant::now() + CONNECT_DEADLINE;
        let mut last_error: Option<String> = None;
        let mut relay_failed = false;
        let mut direct_failed = false;

        loop {
            let deadline = if relay_failed {
                (TokioInstant::now() + Duration::from_secs(4)).min(hard_deadline)
            } else {
                hard_deadline
            };
            tokio::select! {
                _ = sleep_until(deadline) => {
                    let message = if relay_failed {
                        last_error.unwrap_or_else(|| "Could not connect directly or through the relay.".to_string())
                    } else {
                        "Timed out waiting for the sender to connect.".to_string()
                    };
                    return Err::<(SecureChannel, PeerInfo, Route), CoreError>(CoreError::Message(message));
                }
                message = candidate_rx.recv() => {
                    match message {
                        Some(CandidateMsg::Ready { channel, peer, route }) => {
                            return Ok((channel, peer, route));
                        }
                        Some(CandidateMsg::RelayFailed(error)) => {
                            relay_failed = true;
                            last_error = Some(error);
                            if direct_failed {
                                return Err(CoreError::Message(last_error.unwrap_or_default()));
                            }
                        }
                        Some(CandidateMsg::DirectFailed(error)) => {
                            direct_failed = true;
                            last_error = Some(error);
                            if relay_failed {
                                return Err(CoreError::Message(last_error.unwrap_or_default()));
                            }
                        }
                        None => {
                            let message = last_error.unwrap_or_else(|| {
                                "Could not establish a direct or relay connection.".to_string()
                            });
                            return Err(CoreError::Message(message));
                        }
                    }
                }
            }
        }
    };

    let connected = tokio::select! {
        _ = wait_cancel(&mut cancel_rx) => {
            send_event(&events, TaskEvent::Cancelled { id: id.clone() });
            return;
        }
        result = connect => result,
    };
    let (mut channel, peer, route) = match connected {
        Ok(value) => value,
        Err(error) => {
            send_event(
                &events,
                TaskEvent::Failed {
                    id: id.clone(),
                    error: friendly_error(&error),
                },
            );
            return;
        }
    };

    send_event(
        &events,
        TaskEvent::Route {
            id: id.clone(),
            route,
            peer,
        },
    );

    // Phase 2: receive files into the approved folder. ReceiveGuard removes
    // partial files if the task fails, is cancelled, or its future is dropped.
    let receive = async {
        let mut guard = ReceiveGuard::new();
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut progress = |bytes: u64, current: Option<&str>| {
            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(80) || bytes >= expected_total
            {
                last_emit = now;
                send_event(
                    &events,
                    TaskEvent::Progress {
                        id: id.clone(),
                        bytes,
                        current_file: current.map(|s| s.to_string()),
                    },
                );
            }
        };
        let result = receive_files(
            &mut channel,
            &id,
            &expected_files,
            expected_total,
            &target_dir,
            &mut guard,
            &mut progress,
        )
        .await;
        result
    };

    let result = tokio::select! {
        _ = wait_cancel(&mut cancel_rx) => Err(CoreError::Cancelled),
        result = receive => result,
    };
    emit_outcome(&events, &id, result);
}

async fn connect_outgoing(
    task: &OutgoingTask,
) -> Result<(SecureChannel, PeerInfo, Route), CoreError> {
    let mut last_direct_error: Option<CoreError> = None;
    if !task.force_relay {
        for candidate in &task.candidates {
            let address = relay_socket_address(&candidate.host, candidate.port);
            let stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(&address)).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(_)) | Err(_) => continue,
            };
            match timeout(
                HANDSHAKE_TIMEOUT,
                noise_initiator(stream, &task.identity, &task.target_code, &task.device_name),
            )
            .await
            {
                Ok(Ok((channel, peer))) => return Ok((channel, peer, Route::Direct)),
                Ok(Err(error)) => last_direct_error = Some(error),
                Err(_) => {
                    last_direct_error = Some(CoreError::Message(
                        "Direct handshake timed out.".to_string(),
                    ))
                }
            }
        }
    }

    let relay_stream = open_relay_stream(
        &task.relay_host,
        task.relay_port,
        &task.relay_token,
        RelayRole::Initiator,
    )
    .await
    .map_err(|e| {
        CoreError::Message(format!(
            "Direct connection unavailable and relay failed: {}",
            friendly_error(&e)
        ))
    })?;
    let (channel, peer) = timeout(
        HANDSHAKE_TIMEOUT,
        noise_initiator(
            relay_stream,
            &task.identity,
            &task.target_code,
            &task.device_name,
        ),
    )
    .await
    .map_err(|_| CoreError::Message("Relay handshake timed out.".to_string()))??;

    let _ = last_direct_error;
    Ok((channel, peer, Route::Relay))
}

async fn run_outgoing_task(task: OutgoingTask) {
    let OutgoingTask {
        id,
        identity,
        device_name,
        target_code,
        request_id,
        files,
        paths,
        total_bytes,
        candidates,
        relay_host,
        relay_port,
        relay_token,
        force_relay,
        mut cancel_rx,
        events,
    } = task;

    let connector = OutgoingTask {
        id: id.clone(),
        identity: identity.clone(),
        device_name: device_name.clone(),
        target_code: target_code.clone(),
        request_id: request_id.clone(),
        files: files.clone(),
        paths: paths.clone(),
        total_bytes,
        candidates,
        relay_host,
        relay_port,
        relay_token,
        force_relay,
        cancel_rx: cancel_rx.clone(),
        events: events.clone(),
    };

    let connected = tokio::select! {
        _ = wait_cancel(&mut cancel_rx) => {
            send_event(&events, TaskEvent::Cancelled { id: id.clone() });
            return;
        }
        result = connect_outgoing(&connector) => result,
    };
    let (mut channel, peer, route) = match connected {
        Ok(value) => value,
        Err(error) => {
            send_event(
                &events,
                TaskEvent::Failed {
                    id: id.clone(),
                    error: friendly_error(&error),
                },
            );
            return;
        }
    };

    send_event(
        &events,
        TaskEvent::Route {
            id: id.clone(),
            route,
            peer,
        },
    );

    let header = TransferHeader::new(&request_id, files, total_bytes);
    let send = async {
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut progress = |bytes: u64, current: Option<&str>| {
            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(80) || bytes >= total_bytes {
                last_emit = now;
                send_event(
                    &events,
                    TaskEvent::Progress {
                        id: id.clone(),
                        bytes,
                        current_file: current.map(|s| s.to_string()),
                    },
                );
            }
        };
        send_files(&mut channel, &header, &paths, &mut progress).await
    };

    let result = tokio::select! {
        _ = wait_cancel(&mut cancel_rx) => Err(CoreError::Cancelled),
        result = send => result,
    };
    emit_outcome(&events, &id, result);
}
