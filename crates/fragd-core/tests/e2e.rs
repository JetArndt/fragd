use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fragd_core::{EngineConfig, EngineHandle, UiCommand};
use fragd_server::{RunningServer, ServerConfig};
use serde_json::Value;
use tokio::time::Instant;

struct TestEngine {
    engine: EngineHandle,
    code: String,
}

async fn start_server() -> (RunningServer, String) {
    let config = ServerConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        relay_bind: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = fragd_server::start(config)
        .await
        .expect("start test server");
    let url = format!("ws://{}/ws", server.ws_addr);
    (server, url)
}

fn spawn_engine(root: &Path, name: &str, url: &str, force_relay: bool) -> TestEngine {
    let config = EngineConfig {
        data_dir: root.join(format!("home-{name}")),
        server_url: url.to_string(),
        device_name: Some(name.to_string()),
        announce_addr: None,
        default_save_dir: Some(root.join(format!("default-downloads-{name}"))),
        force_relay,
        local: false,
        local_allow_host: true,
    };
    let engine = EngineHandle::spawn(config, Arc::new(|| {})).expect("spawn engine");
    let code = engine.code().to_string();
    TestEngine { engine, code }
}

fn spawn_local_engine(root: &Path, name: &str, force_relay: bool, allow_host: bool) -> TestEngine {
    let config = EngineConfig {
        data_dir: root.join(format!("local-home-{name}")),
        server_url: String::new(),
        device_name: Some(name.to_string()),
        announce_addr: None,
        default_save_dir: Some(root.join(format!("local-downloads-{name}"))),
        force_relay,
        local: true,
        local_allow_host: allow_host,
    };
    let engine = EngineHandle::spawn(config, Arc::new(|| {})).expect("spawn local engine");
    let code = engine.code().to_string();
    TestEngine { engine, code }
}

async fn wait_for<F>(engine: &EngineHandle, seconds: u64, what: &str, predicate: F) -> Value
where
    F: Fn(&Value) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let snapshot = engine.snapshot();
        if predicate(&snapshot) {
            return snapshot;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {what}; last snapshot:\n{}",
                serde_json::to_string_pretty(&snapshot).unwrap_or_default()
            );
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn wait_online(engine: &EngineHandle) {
    wait_for(engine, 8, "engine online", |s| {
        s["connection"]["state"] == "online"
    })
    .await;
}

fn transfer<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["transfers"]
        .as_array()
        .and_then(|list| list.iter().find(|t| t["id"] == id))
        .unwrap_or_else(|| panic!("transfer {id} not found in snapshot: {snapshot}"))
}

fn has_transfer(snapshot: &Value, id: &str, state: &str) -> bool {
    snapshot["transfers"]
        .as_array()
        .map(|list| list.iter().any(|t| t["id"] == id && t["state"] == state))
        .unwrap_or(false)
}

fn write_test_files(dir: &Path) -> (Vec<PathBuf>, Vec<u8>, Vec<u8>) {
    fs::create_dir_all(dir).unwrap();
    let hello = b"hello from FRAGD\n".to_vec();
    let big: Vec<u8> = (0..(fragd_core::transport::CHUNK_SIZE * 2 + 137))
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    let hello_path = dir.join("hello.txt");
    let big_path = dir.join("large file.bin");
    let empty_path = dir.join("empty.dat");
    fs::write(&hello_path, &hello).unwrap();
    fs::write(&big_path, &big).unwrap();
    fs::write(&empty_path, b"").unwrap();
    (vec![hello_path, big_path, empty_path], hello, big)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_transfer_waits_for_consent_and_preserves_bytes() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "Sender", &url, false);
    let receiver = spawn_engine(root.path(), "Receiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    assert_ne!(sender.code, receiver.code);
    assert_eq!(sender.code.len(), 6);

    let (files, hello, big) = write_test_files(&root.path().join("inputs"));
    let out_dir = root.path().join("chosen-output");
    fs::create_dir_all(&out_dir).unwrap();

    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files,
        })
        .unwrap();

    let sent = wait_for(&sender.engine, 5, "outgoing waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        sent["transfers"][0]["total_bytes"],
        (hello.len() + big.len()) as u64
    );

    let incoming = wait_for(&receiver.engine, 5, "incoming request", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;
    let request = transfer(&incoming, &id);
    assert_eq!(request["peer_code"], sender.code);
    assert_eq!(request["peer_name"], "Sender");
    assert_eq!(request["files"].as_array().unwrap().len(), 3);
    assert!(request["save_dir"].is_null());
    assert!(request["default_save_dir"]
        .as_str()
        .unwrap()
        .contains(&sender.code));

    // Explicit consent: nothing may be written and the sender must keep waiting.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(sender.engine.snapshot()["transfers"][0]["state"], "waiting");
    assert!(has_transfer(&receiver.engine.snapshot(), &id, "incoming"));
    assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 0);

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: true,
            save_dir: Some(out_dir.clone()),
        })
        .unwrap();

    let (done_sender, done_receiver) = tokio::join!(
        wait_for(&sender.engine, 20, "sender completed", |s| has_transfer(
            s,
            &id,
            "completed"
        )),
        wait_for(
            &receiver.engine,
            20,
            "receiver completed",
            |s| has_transfer(s, &id, "completed")
        )
    );

    let sent_view = transfer(&done_sender, &id);
    let recv_view = transfer(&done_receiver, &id);
    assert_eq!(sent_view["route"], "direct");
    assert_eq!(recv_view["route"], "direct");
    assert_eq!(sent_view["peer_name"], "Receiver");
    assert_eq!(recv_view["peer_name"], "Sender");
    assert_eq!(
        recv_view["save_dir"].as_str().unwrap(),
        out_dir.to_string_lossy()
    );
    assert_eq!(sent_view["bytes_transferred"], sent_view["total_bytes"]);
    assert_eq!(recv_view["bytes_transferred"], recv_view["total_bytes"]);

    assert_eq!(fs::read(out_dir.join("hello.txt")).unwrap(), hello);
    assert_eq!(fs::read(out_dir.join("large file.bin")).unwrap(), big);
    assert_eq!(fs::read(out_dir.join("empty.dat")).unwrap(), b"");
    let names: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names.len(),
        3,
        "no temporary files should remain: {names:?}"
    );
    assert!(!names.iter().any(|n| n.ends_with(".part")));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_fallback_completes_end_to_end_when_direct_is_disabled() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "RelaySender", &url, true);
    let receiver = spawn_engine(root.path(), "RelayReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    let input = root.path().join("relay-input.bin");
    let payload: Vec<u8> = (0..250_000).map(|i| (i % 239) as u8).collect();
    fs::write(&input, &payload).unwrap();
    let out_dir = root.path().join("relay-output");
    fs::create_dir_all(&out_dir).unwrap();

    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "relay request waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    wait_for(&receiver.engine, 5, "relay incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: true,
            save_dir: Some(out_dir.clone()),
        })
        .unwrap();

    let (done_sender, done_receiver) = tokio::join!(
        wait_for(&sender.engine, 20, "sender completed over relay", |s| {
            has_transfer(s, &id, "completed")
        }),
        wait_for(&receiver.engine, 20, "receiver completed over relay", |s| {
            has_transfer(s, &id, "completed")
        })
    );
    assert_eq!(transfer(&done_sender, &id)["route"], "relay");
    assert_eq!(transfer(&done_receiver, &id)["route"], "relay");
    assert_eq!(fs::read(out_dir.join("relay-input.bin")).unwrap(), payload);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepting_without_a_folder_uses_the_announced_per_transfer_folder() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "DefaultSender", &url, false);
    let receiver = spawn_engine(root.path(), "DefaultReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    let input = root.path().join("default-destination.txt");
    fs::write(&input, b"save me in the announced folder").unwrap();
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    let incoming = wait_for(&receiver.engine, 5, "incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;
    let announced = transfer(&incoming, &id)["default_save_dir"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        announced,
        root.path()
            .join("default-downloads-DefaultReceiver")
            .join(format!("{}-{}", sender.code, &id[..8]))
            .to_string_lossy()
    );

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: true,
            save_dir: None,
        })
        .unwrap();
    let done = wait_for(&receiver.engine, 20, "receiver completed", |s| {
        has_transfer(s, &id, "completed")
    })
    .await;
    let view = transfer(&done, &id);
    assert_eq!(view["save_dir"], announced);
    assert_eq!(
        fs::read(Path::new(&announced).join("default-destination.txt")).unwrap(),
        b"save me in the announced folder"
    );
    assert!(Path::new(&announced).is_dir());

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decline_is_reported_to_sender_and_writes_nothing() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "DeclineSender", &url, false);
    let receiver = spawn_engine(root.path(), "DeclineReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    let input = root.path().join("declined.txt");
    fs::write(&input, b"do not write me").unwrap();
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    wait_for(&receiver.engine, 5, "incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: false,
            save_dir: None,
        })
        .unwrap();

    let (done_sender, done_receiver) = tokio::join!(
        wait_for(&sender.engine, 5, "sender declined", |s| has_transfer(
            s, &id, "declined"
        )),
        wait_for(&receiver.engine, 5, "receiver declined", |s| has_transfer(
            s, &id, "declined"
        ))
    );
    assert!(transfer(&done_sender, &id)["error"]
        .as_str()
        .unwrap()
        .contains("declined"));
    assert!(transfer(&done_receiver, &id)["save_dir"].is_null());
    assert!(!root
        .path()
        .join("default-downloads-DeclineReceiver")
        .exists());

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_pending_request_notifies_both_sides_and_can_be_dismissed() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "CancelSender", &url, false);
    let receiver = spawn_engine(root.path(), "CancelReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    let input = root.path().join("cancel.bin");
    fs::write(&input, vec![7u8; 4096]).unwrap();
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    wait_for(&receiver.engine, 5, "incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;

    sender
        .engine
        .send(UiCommand::CancelTransfer {
            transfer_id: id.clone(),
        })
        .unwrap();
    wait_for(&sender.engine, 5, "sender cancelled", |s| {
        has_transfer(s, &id, "cancelled")
    })
    .await;
    wait_for(&receiver.engine, 5, "receiver cancelled", |s| {
        has_transfer(s, &id, "cancelled")
    })
    .await;

    sender
        .engine
        .send(UiCommand::DismissTransfer {
            transfer_id: id.clone(),
        })
        .unwrap();
    wait_for(&sender.engine, 5, "dismissed", |s| {
        s["transfers"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(false)
    })
    .await;

    server.shutdown().await;
}

fn has_shortcut(snapshot: &Value, code: &str, name: &str) -> bool {
    snapshot["shortcuts"]
        .as_array()
        .map(|list| {
            list.iter()
                .any(|item| item["code"] == code && item["name"] == name)
        })
        .unwrap_or(false)
}

fn shortcut_field(snapshot: &Value, code: &str, field: &str) -> String {
    snapshot["shortcuts"]
        .as_array()
        .and_then(|list| list.iter().find(|item| item["code"] == code))
        .and_then(|item| item[field].as_str())
        .unwrap_or("")
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_code_and_pc_shortcuts_survive_a_restart() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "KeepSender", &url, false);
    let receiver = spawn_engine(root.path(), "KeepReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;
    let sender_code = sender.code.clone();
    let receiver_code = receiver.code.clone();

    let input = root.path().join("keep.txt");
    fs::write(&input, b"keep this shortcut").unwrap();
    let out_dir = root.path().join("keep-output");
    fs::create_dir_all(&out_dir).unwrap();

    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver_code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    // Cards are only added for completed transfers, never for unaccepted requests.
    assert!(sent["shortcuts"].as_array().unwrap().is_empty());

    let incoming = wait_for(&receiver.engine, 5, "incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;
    assert!(incoming["shortcuts"].as_array().unwrap().is_empty());

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: true,
            save_dir: Some(out_dir),
        })
        .unwrap();
    let (done_sender, _done_receiver) = tokio::join!(
        wait_for(&sender.engine, 20, "sender completed", |s| has_transfer(
            s,
            &id,
            "completed"
        )),
        wait_for(
            &receiver.engine,
            20,
            "receiver completed",
            |s| has_transfer(s, &id, "completed")
        )
    );
    // After the handshake both sides have a card with the real name, platform,
    // a random color and the Inter font.
    assert!(has_shortcut(&done_sender, &receiver_code, "KeepReceiver"));
    let sender_color = shortcut_field(&done_sender, &receiver_code, "color");
    assert!(sender_color.starts_with('#') && sender_color.len() == 7);
    assert_eq!(
        shortcut_field(&done_sender, &receiver_code, "platform"),
        std::env::consts::OS
    );
    assert_eq!(
        shortcut_field(&done_sender, &receiver_code, "font"),
        "inter"
    );
    let done_receiver = receiver.engine.snapshot();
    assert!(has_shortcut(&done_receiver, &sender_code, "KeepSender"));
    assert_eq!(
        shortcut_field(&done_receiver, &sender_code, "platform"),
        std::env::consts::OS
    );
    assert_eq!(
        shortcut_field(&done_receiver, &sender_code, "font"),
        "inter"
    );

    // Restart both engines with the same data folders: codes and cards persist.
    drop(sender);
    drop(receiver);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let sender2 = spawn_engine(root.path(), "KeepSender", &url, false);
    let receiver2 = spawn_engine(root.path(), "KeepReceiver", &url, false);
    assert_eq!(sender2.code, sender_code, "device code must be stable");
    assert_eq!(receiver2.code, receiver_code, "device code must be stable");
    wait_online(&sender2.engine).await;
    wait_online(&receiver2.engine).await;

    let sender_snapshot = sender2.engine.snapshot();
    assert!(has_shortcut(
        &sender_snapshot,
        &receiver_code,
        "KeepReceiver"
    ));
    assert_eq!(
        shortcut_field(&sender_snapshot, &receiver_code, "color"),
        sender_color
    );
    let receiver_snapshot = receiver2.engine.snapshot();
    assert!(has_shortcut(&receiver_snapshot, &sender_code, "KeepSender"));

    // Right-click editing: change name, color and font of a PC card.
    sender2
        .engine
        .send(UiCommand::UpdateShortcut {
            code: receiver_code.clone(),
            name: Some("Best Friend".to_string()),
            color: Some("#123456".to_string()),
            font: Some("georgia".to_string()),
        })
        .unwrap();
    let edited = wait_for(&sender2.engine, 5, "shortcut edited", |s| {
        shortcut_field(s, &receiver_code, "name") == "Best Friend"
    })
    .await;
    assert_eq!(
        shortcut_field(&edited, &receiver_code, "name"),
        "Best Friend"
    );
    assert_eq!(shortcut_field(&edited, &receiver_code, "color"), "#123456");
    assert_eq!(shortcut_field(&edited, &receiver_code, "font"), "georgia");
    assert_eq!(
        shortcut_field(&edited, &receiver_code, "platform"),
        std::env::consts::OS
    );

    // Invalid colors/fonts are rejected (font falls back to Inter, color is kept).
    sender2
        .engine
        .send(UiCommand::UpdateShortcut {
            code: receiver_code.clone(),
            name: None,
            color: Some("red; background:url(x)".to_string()),
            font: Some("not-a-font".to_string()),
        })
        .unwrap();
    let sanitized = wait_for(&sender2.engine, 5, "shortcut sanitized", |s| {
        shortcut_field(s, &receiver_code, "font") == "inter"
    })
    .await;
    assert_eq!(
        shortcut_field(&sanitized, &receiver_code, "color"),
        "#123456"
    );
    // Set the font back to Georgia for the persistence check below.
    sender2
        .engine
        .send(UiCommand::UpdateShortcut {
            code: receiver_code.clone(),
            name: None,
            color: None,
            font: Some("georgia".to_string()),
        })
        .unwrap();
    wait_for(&sender2.engine, 5, "font restored", |s| {
        shortcut_field(s, &receiver_code, "font") == "georgia"
    })
    .await;

    // Edits are written to disk and survive a restart.
    drop(sender2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sender3 = spawn_engine(root.path(), "KeepSender", &url, false);
    wait_online(&sender3.engine).await;
    let persisted = sender3.engine.snapshot();
    assert_eq!(
        shortcut_field(&persisted, &receiver_code, "name"),
        "Best Friend"
    );
    assert_eq!(
        shortcut_field(&persisted, &receiver_code, "color"),
        "#123456"
    );
    assert_eq!(
        shortcut_field(&persisted, &receiver_code, "font"),
        "georgia"
    );

    // Removing one side's card does not affect the other side and is persisted.
    sender3
        .engine
        .send(UiCommand::RemoveShortcut {
            code: receiver_code.clone(),
        })
        .unwrap();
    wait_for(&sender3.engine, 5, "shortcut removed", |s| {
        s["shortcuts"]
            .as_array()
            .map(|list| {
                list.iter()
                    .all(|item| item["code"] != receiver_code.as_str())
            })
            .unwrap_or(false)
    })
    .await;
    assert!(has_shortcut(
        &receiver2.engine.snapshot(),
        &sender_code,
        "KeepSender"
    ));
    let file =
        fs::read_to_string(root.path().join("home-KeepSender").join("shortcuts.json")).unwrap();
    assert!(!file.contains(&receiver_code));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_lan_mode_discovers_hosts_and_transfers_without_a_manual_server() {
    let root = tempfile::tempdir().unwrap();
    // A PC on the LAN hosts the embedded relay.
    let sender = spawn_local_engine(root.path(), "LocalSender", false, true);
    wait_for(&sender.engine, 12, "local host online", |s| {
        s["connection"]["state"] == "online"
    })
    .await;

    // A phone-like client never hosts a relay; it discovers and joins the PC.
    let receiver = spawn_local_engine(root.path(), "LocalReceiver", false, false);
    wait_for(&receiver.engine, 12, "local client online", |s| {
        s["connection"]["state"] == "online"
    })
    .await;
    assert_ne!(sender.code, receiver.code);

    // The subnet scan fallback recognizes the host through /healthz.
    assert!(
        fragd_core::local::probe_relay_http(std::net::Ipv4Addr::LOCALHOST)
            .await
            .is_some(),
        "embedded host must answer the LAN scan health probe"
    );

    let input = root.path().join("local-lan.txt");
    fs::write(&input, b"local network transfer").unwrap();
    let out_dir = root.path().join("local-output");
    fs::create_dir_all(&out_dir).unwrap();

    // PC -> phone.
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![input],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 8, "local request waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    wait_for(&receiver.engine, 8, "local request incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: true,
            save_dir: Some(out_dir.clone()),
        })
        .unwrap();
    let (done_sender, done_receiver) = tokio::join!(
        wait_for(&sender.engine, 20, "local sender completed", |s| {
            has_transfer(s, &id, "completed")
        }),
        wait_for(&receiver.engine, 20, "local receiver completed", |s| {
            has_transfer(s, &id, "completed")
        })
    );
    assert!(matches!(
        transfer(&done_sender, &id)["route"].as_str(),
        Some("direct") | Some("relay")
    ));
    assert!(matches!(
        transfer(&done_receiver, &id)["route"].as_str(),
        Some("direct") | Some("relay")
    ));
    assert_eq!(
        fs::read(out_dir.join("local-lan.txt")).unwrap(),
        b"local network transfer"
    );

    // Phone -> PC.
    let reply = root.path().join("local-reply.txt");
    fs::write(&reply, b"reply from client").unwrap();
    let reply_dir = root.path().join("local-reply-output");
    fs::create_dir_all(&reply_dir).unwrap();
    receiver
        .engine
        .send(UiCommand::SendRequest {
            to: sender.code.clone(),
            files: vec![reply],
        })
        .unwrap();
    let sent = wait_for(&receiver.engine, 8, "local client request waiting", |s| {
        s["transfers"].as_array().is_some_and(|list| {
            list.iter().any(|item| {
                item["state"] == "waiting"
                    && item["peer_code"].as_str() == Some(sender.code.as_str())
            })
        })
    })
    .await;
    let reply_id = sent["transfers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| {
            item["state"] == "waiting" && item["peer_code"].as_str() == Some(sender.code.as_str())
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for(&sender.engine, 8, "local host request incoming", |s| {
        has_transfer(s, &reply_id, "incoming")
    })
    .await;
    sender
        .engine
        .send(UiCommand::RespondRequest {
            request_id: reply_id.clone(),
            accept: true,
            save_dir: Some(reply_dir.clone()),
        })
        .unwrap();
    let (done_client, done_host) = tokio::join!(
        wait_for(&receiver.engine, 20, "local client completed", |s| {
            has_transfer(s, &reply_id, "completed")
        }),
        wait_for(&sender.engine, 20, "local host completed", |s| {
            has_transfer(s, &reply_id, "completed")
        })
    );
    assert!(matches!(
        transfer(&done_client, &reply_id)["route"].as_str(),
        Some("direct") | Some("relay")
    ));
    assert!(matches!(
        transfer(&done_host, &reply_id)["route"].as_str(),
        Some("direct") | Some("relay")
    ));
    assert_eq!(
        fs::read(reply_dir.join("local-reply.txt")).unwrap(),
        b"reply from client"
    );

    // With no PC host around, a client-only device reports the missing host
    // and does not start its own relay.
    drop(receiver);
    drop(sender);
    let port = fragd_core::local::LOCAL_WS_PORT;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)) {
            Ok(listener) => {
                drop(listener);
                break;
            }
            Err(_) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("host relay port was not released: {error}"),
        }
    }
    let phone = spawn_local_engine(root.path(), "LocalPhoneOnly", false, false);
    wait_for(&phone.engine, 14, "client-only reports no host", |s| {
        s["connection"]["state"] == "offline"
            && s["connection"]["error"]
                .as_str()
                .map(|error| error.contains("FRAGD host"))
                .unwrap_or(false)
    })
    .await;
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port));
    assert!(
        listener.is_ok(),
        "a client-only device must not host the local relay"
    );
    drop(listener);
    drop(phone);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outgoing_requests_are_limited_to_one_every_five_seconds() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "CooldownSender", &url, false);
    let receiver = spawn_engine(root.path(), "CooldownReceiver", &url, false);
    wait_online(&sender.engine).await;
    wait_online(&receiver.engine).await;

    let first = root.path().join("first.txt");
    let second = root.path().join("second.txt");
    fs::write(&first, b"first request").unwrap();
    fs::write(&second, b"second request").unwrap();

    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![first],
        })
        .unwrap();
    let sent = wait_for(&sender.engine, 5, "first request waiting", |s| {
        s["transfers"][0]["state"] == "waiting"
    })
    .await;
    let id = sent["transfers"][0]["id"].as_str().unwrap().to_string();
    wait_for(&receiver.engine, 5, "first request incoming", |s| {
        has_transfer(s, &id, "incoming")
    })
    .await;

    // A second click immediately after the first must be rejected locally.
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: receiver.code.clone(),
            files: vec![second],
        })
        .unwrap();
    let limited = wait_for(&sender.engine, 5, "cooldown notice", |s| {
        s["notice"]["message"]
            .as_str()
            .map(|message| message.contains("Please wait"))
            .unwrap_or(false)
    })
    .await;
    assert_eq!(limited["notice"]["level"], "error");
    assert_eq!(limited["transfers"].as_array().unwrap().len(), 1);
    let receiver_snapshot = receiver.engine.snapshot();
    assert_eq!(
        receiver_snapshot["transfers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["direction"] == "receive" && t["state"] == "incoming")
            .count(),
        1,
        "the recipient must not receive the throttled request"
    );

    receiver
        .engine
        .send(UiCommand::RespondRequest {
            request_id: id.clone(),
            accept: false,
            save_dir: None,
        })
        .unwrap();
    wait_for(&sender.engine, 5, "first request declined", |s| {
        has_transfer(s, &id, "declined")
    })
    .await;

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sending_to_an_offline_code_fails_with_a_clear_error() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let sender = spawn_engine(root.path(), "OfflineSender", &url, false);
    wait_online(&sender.engine).await;

    let input = root.path().join("offline.txt");
    fs::write(&input, b"nobody is listening").unwrap();
    let target = if sender.code != "000000" {
        "000000"
    } else {
        "zzzzzz"
    };
    sender
        .engine
        .send(UiCommand::SendRequest {
            to: target.to_string(),
            files: vec![input],
        })
        .unwrap();
    let failed = wait_for(&sender.engine, 5, "offline failure", |s| {
        s["transfers"][0]["state"] == "failed"
    })
    .await;
    let error = failed["transfers"][0]["error"].as_str().unwrap();
    assert!(error.contains("offline"), "unexpected error: {error}");

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_commands_produce_a_notice_without_crashing() {
    let (server, url) = start_server().await;
    let root = tempfile::tempdir().unwrap();
    let engine = spawn_engine(root.path(), "ValidationHost", &url, false);
    wait_online(&engine.engine).await;

    engine
        .engine
        .send(UiCommand::SendRequest {
            to: engine.code.clone(),
            files: vec![root.path().join("anything")],
        })
        .unwrap();
    let snapshot = wait_for(&engine.engine, 5, "notice", |s| {
        s["notice"]["message"]
            .as_str()
            .map(|m| m.contains("cannot send"))
            .unwrap_or(false)
    })
    .await;
    assert_eq!(snapshot["notice"]["level"], "error");
    assert!(snapshot["transfers"].as_array().unwrap().is_empty());

    engine
        .engine
        .send(UiCommand::RespondRequest {
            request_id: "0".repeat(32),
            accept: true,
            save_dir: None,
        })
        .unwrap();
    wait_for(&engine.engine, 5, "missing request notice", |s| {
        s["notice"]["message"]
            .as_str()
            .map(|m| m.contains("no longer exists"))
            .unwrap_or(false)
    })
    .await;

    server.shutdown().await;
}
