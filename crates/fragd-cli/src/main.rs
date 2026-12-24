use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fragd_core::identity::{default_data_dir, default_download_dir};
use fragd_core::{EngineConfig, EngineHandle, Identity, UiCommand, DEFAULT_SERVER_URL};

fn usage() -> ! {
    eprintln!(
        "FRAGD headless client\n\n\
         Usage:\n\
           fragd id    [--home DIR]\n\
           fragd send  [--home DIR] [--server URL | --local] [--name NAME] <device-code> <file>...\n\
           fragd recv  [--home DIR] [--server URL | --local] [--name NAME] [--save-dir DIR] [--yes]\n\n\
         Environment: FRAGD_HOME, FRAGD_SERVER_URL, FRAGD_DEVICE_NAME, FRAGD_ANNOUNCE_ADDR\n\
         Without --server/FRAGD_SERVER_URL, FRAGD runs in LAN mode (automatic local relay discovery).\n\
         The manual fallback server URL is {DEFAULT_SERVER_URL}."
    );
    std::process::exit(2);
}

struct Options {
    home: Option<PathBuf>,
    server: Option<String>,
    name: Option<String>,
    save_dir: Option<PathBuf>,
    yes: bool,
    local: bool,
    positional: Vec<String>,
}

fn parse_options(args: &[String]) -> Options {
    let mut options = Options {
        home: None,
        server: None,
        name: None,
        save_dir: None,
        yes: false,
        local: false,
        positional: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--home" => {
                i += 1;
                options.home = Some(PathBuf::from(args.get(i).unwrap_or_else(|| {
                    eprintln!("fragd: --home requires a value");
                    std::process::exit(2);
                })));
            }
            "--server" => {
                i += 1;
                options.server = Some(args.get(i).cloned().unwrap_or_else(|| {
                    eprintln!("fragd: --server requires a value");
                    std::process::exit(2);
                }));
            }
            "--name" => {
                i += 1;
                options.name = Some(args.get(i).cloned().unwrap_or_else(|| {
                    eprintln!("fragd: --name requires a value");
                    std::process::exit(2);
                }));
            }
            "--save-dir" => {
                i += 1;
                options.save_dir = Some(PathBuf::from(args.get(i).unwrap_or_else(|| {
                    eprintln!("fragd: --save-dir requires a value");
                    std::process::exit(2);
                })));
            }
            "--yes" | "-y" => options.yes = true,
            "--local" => options.local = true,
            "-h" | "--help" => usage(),
            other if other.starts_with("--") => {
                eprintln!("fragd: unknown option '{other}'");
                usage();
            }
            other => options.positional.push(other.to_string()),
        }
        i += 1;
    }
    options
}

fn build_config(options: &Options) -> EngineConfig {
    let data_dir = options
        .home
        .clone()
        .or_else(|| std::env::var_os("FRAGD_HOME").map(PathBuf::from))
        .unwrap_or_else(default_data_dir);
    let explicit_server = options
        .server
        .clone()
        .or_else(|| std::env::var("FRAGD_SERVER_URL").ok())
        .filter(|s| !s.trim().is_empty());
    let local = options.local || explicit_server.is_none();
    let server_url = explicit_server.unwrap_or_else(|| DEFAULT_SERVER_URL.to_string());
    EngineConfig {
        local,
        data_dir,
        server_url,
        device_name: options
            .name
            .clone()
            .or_else(|| std::env::var("FRAGD_DEVICE_NAME").ok()),
        announce_addr: std::env::var("FRAGD_ANNOUNCE_ADDR").ok(),
        default_save_dir: Some(default_download_dir()),
        force_relay: std::env::var("FRAGD_FORCE_RELAY")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false),
        local_allow_host: true,
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn command_id(options: &Options) {
    let config = build_config(options);
    match Identity::load_or_create(&config.data_dir) {
        Ok(identity) => {
            println!("device code : {}", identity.code());
            println!("data dir    : {}", config.data_dir.display());
            println!("server      : {}", config.server_url);
            println!("save folder : {}", default_download_dir().display());
        }
        Err(error) => {
            eprintln!("fragd: {error}");
            std::process::exit(1);
        }
    }
}

fn spawn_engine(options: &Options) -> Result<EngineHandle, String> {
    let config = build_config(options);
    EngineHandle::spawn(config, Arc::new(|| {})).map_err(|e| e.to_string())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(subcommand) = args.first().cloned() else {
        usage();
    };
    if subcommand == "-h" || subcommand == "--help" {
        usage();
    }
    let options = parse_options(&args[1..]);

    match subcommand.as_str() {
        "id" => command_id(&options),
        "send" => {
            if options.positional.len() < 2 {
                eprintln!("fragd: usage: fragd send <device-code> <file>...");
                std::process::exit(2);
            }
            std::process::exit(command_send(options).await);
        }
        "recv" | "receive" => {
            std::process::exit(command_receive(options).await);
        }
        other => {
            eprintln!("fragd: unknown command '{other}'");
            usage();
        }
    }
}

async fn command_send(options: Options) -> i32 {
    let target = options.positional[0].clone();
    let files: Vec<PathBuf> = options.positional[1..].iter().map(PathBuf::from).collect();
    let mut engine = match spawn_engine(&options) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("fragd: {error}");
            return 1;
        }
    };
    let started = tokio::time::Instant::now();
    loop {
        let snapshot = engine.snapshot();
        if snapshot["connection"]["state"] == "online" {
            break;
        }
        if started.elapsed() > Duration::from_secs(15) {
            let error = snapshot["connection"]["error"]
                .as_str()
                .unwrap_or("relay unavailable");
            eprintln!("fragd: not connected: {error}");
            engine.shutdown();
            return 1;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("[{}] connected as {}", engine.code(), engine.code());
    let _ = engine.send(UiCommand::SendRequest {
        to: target.clone(),
        files,
    });

    let mut last_state = String::new();
    let mut last_bucket = u64::MAX;
    let mut seen_notice = engine.snapshot()["notice"]["seq"].as_u64().unwrap_or(0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30 * 60);
    loop {
        let snapshot = engine.snapshot();
        if let Some(seq) = snapshot["notice"]["seq"].as_u64() {
            if seq > seen_notice {
                seen_notice = seq;
                eprintln!(
                    "fragd: {}: {}",
                    snapshot["notice"]["level"].as_str().unwrap_or("info"),
                    snapshot["notice"]["message"].as_str().unwrap_or("")
                );
            }
        }
        let transfers = snapshot["transfers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for transfer in &transfers {
            let state = transfer["state"].as_str().unwrap_or("").to_string();
            if state != last_state {
                last_state = state.clone();
                let total = transfer["total_bytes"].as_u64().unwrap_or(0);
                let files = transfer["files"].as_array().map(|a| a.len()).unwrap_or(0);
                let peer = transfer["peer_code"].as_str().unwrap_or(&target);
                match state.as_str() {
                    "waiting" => println!(
                        "Waiting for {peer} to accept {files} file(s), {}.",
                        human_bytes(total)
                    ),
                    "connecting" => {
                        println!("{peer} accepted. Finding the fastest encrypted path...")
                    }
                    "transferring" => println!("Transferring to {peer}..."),
                    "completed" => {
                        println!("Sent {files} file(s) ({}) to {peer}.", human_bytes(total));
                        engine.shutdown();
                        return 0;
                    }
                    "declined" => {
                        eprintln!("{peer} declined the request.");
                        engine.shutdown();
                        return 1;
                    }
                    "cancelled" => {
                        eprintln!("Transfer cancelled.");
                        engine.shutdown();
                        return 1;
                    }
                    "failed" => {
                        eprintln!(
                            "Transfer failed: {}",
                            transfer["error"].as_str().unwrap_or("unknown error")
                        );
                        engine.shutdown();
                        return 1;
                    }
                    _ => {}
                }
            }
            if state == "transferring" {
                let bytes = transfer["bytes_transferred"].as_u64().unwrap_or(0);
                let total = transfer["total_bytes"].as_u64().unwrap_or(0).max(1);
                let bucket = (bytes.saturating_mul(10) / total).min(9);
                if bucket != last_bucket {
                    last_bucket = bucket;
                    let route = transfer["route"].as_str().unwrap_or("secure");
                    println!(
                        "  {:>3}%  {} / {}  ({route})",
                        bucket * 10,
                        human_bytes(bytes),
                        human_bytes(total)
                    );
                    let _ = io::stdout().flush();
                }
            }
        }
        if tokio::time::Instant::now() > deadline {
            eprintln!("fragd: timed out waiting for transfer.");
            engine.shutdown();
            return 1;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

async fn command_receive(options: Options) -> i32 {
    let mut engine = match spawn_engine(&options) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("fragd: {error}");
            return 1;
        }
    };
    println!("FRAGD device code: {}", engine.code());
    println!("Waiting for transfer requests. Press Ctrl+C to stop.");
    let mut printed_online = false;
    let mut notified = HashSet::<String>::new();
    let mut terminal_seen = HashSet::<String>::new();
    let mut last_online_state = String::new();
    let mut seen_notice = 0u64;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\nStopping.");
                engine.shutdown();
                return 0;
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        let snapshot = engine.snapshot();
        let connection = snapshot["connection"]["state"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if connection != last_online_state {
            last_online_state = connection.clone();
            if connection == "online" && !printed_online {
                printed_online = true;
                println!("Connected. Share your code: {}", engine.code());
            } else if connection == "offline" {
                eprintln!(
                    "Offline: {}",
                    snapshot["connection"]["error"]
                        .as_str()
                        .unwrap_or("relay unavailable")
                );
            }
        }
        if let Some(seq) = snapshot["notice"]["seq"].as_u64() {
            if seq > seen_notice {
                seen_notice = seq;
                eprintln!(
                    "fragd: {}: {}",
                    snapshot["notice"]["level"].as_str().unwrap_or("info"),
                    snapshot["notice"]["message"].as_str().unwrap_or("")
                );
            }
        }
        let transfers = snapshot["transfers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for transfer in &transfers {
            let id = transfer["id"].as_str().unwrap_or("").to_string();
            let direction = transfer["direction"].as_str().unwrap_or("");
            let state = transfer["state"].as_str().unwrap_or("");
            let peer = transfer["peer_code"].as_str().unwrap_or("");
            let files = transfer["files"].as_array().cloned().unwrap_or_default();
            let total = transfer["total_bytes"].as_u64().unwrap_or(0);

            if direction == "receive" && state == "incoming" && notified.insert(id.clone()) {
                println!(
                    "\nIncoming request from {peer} ({}):",
                    transfer["peer_name"].as_str().unwrap_or("device")
                );
                for file in &files {
                    println!(
                        "  {:<10} {}",
                        human_bytes(file["size"].as_u64().unwrap_or(0)),
                        file["name"].as_str().unwrap_or("?")
                    );
                }
                println!("  Total: {}", human_bytes(total));
                let accept = if options.yes {
                    true
                } else {
                    print!("Accept? [y/N] ");
                    let _ = io::stdout().flush();
                    let mut answer = String::new();
                    let _ = io::stdin().read_line(&mut answer);
                    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
                };
                if !accept {
                    let _ = engine.send(UiCommand::RespondRequest {
                        request_id: id.clone(),
                        accept: false,
                        save_dir: None,
                    });
                    println!("Declined.");
                } else {
                    let _ = engine.send(UiCommand::RespondRequest {
                        request_id: id.clone(),
                        accept: true,
                        save_dir: options.save_dir.clone(),
                    });
                }
            }
            if state == "transferring" && direction == "receive" {
                let bytes = transfer["bytes_transferred"].as_u64().unwrap_or(0);
                let pct = (bytes.saturating_mul(100) / total.max(1)).min(100);
                if pct % 10 == 0 {
                    // Progress lines are intentionally lightweight for scripts.
                    let marker = format!("{}-{}", id, pct);
                    if terminal_seen.insert(marker) {
                        println!("  Receiving: {pct}% ({})", human_bytes(bytes));
                    }
                }
            } else if matches!(
                state,
                "completed" | "failed" | "declined" | "cancelled" | "waiting" | "connecting"
            ) {
                let marker = format!("{state}-{id}");
                if terminal_seen.insert(marker) {
                    match state {
                        "completed" => {
                            let dir = transfer["save_dir"].as_str().unwrap_or("");
                            println!(
                                "Completed: received {} file(s) from {peer} into {dir}",
                                files.len()
                            );
                        }
                        "failed" => println!(
                            "Transfer with {peer} failed: {}",
                            transfer["error"].as_str().unwrap_or("unknown error")
                        ),
                        "waiting" => println!("Request sent to {peer}. Waiting for acceptance..."),
                        "connecting" => println!("Connecting to {peer}..."),
                        "declined" => println!("Request from {peer} declined."),
                        "cancelled" => println!("Transfer with {peer} cancelled."),
                        _ => {}
                    }
                }
            }
        }
    }
}
