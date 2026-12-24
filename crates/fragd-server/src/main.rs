use std::net::SocketAddr;

use fragd_server::{start, ServerConfig};

fn usage() -> ! {
    eprintln!(
        "FRAGD relay server\n\n\
         Usage: fragd-server [options]\n\n\
         Options:\n\
           --bind <addr>                WebSocket signaling address (default 127.0.0.1:8787)\n\
           --relay-bind <addr>          TCP relay bind address      (default 127.0.0.1:8788)\n\
           --relay-public-host <host>   Host clients use for the relay TCP port (default: request Host)\n\
           --relay-public-port <port>   Relay port advertised to clients (default: bound relay port)\n\
           --max-forward <n>            Forwarded signals per client per minute (default 120)\n\
           -h, --help                   Show this help\n\n\
         For internet use, put the WebSocket endpoint behind TLS (wss://) and expose the\n\
         relay TCP port. Transfer data remains end-to-end encrypted in all deployments."
    );
    std::process::exit(2);
}

fn parse_addr(value: &str) -> SocketAddr {
    value.parse().unwrap_or_else(|_| {
        eprintln!("fragd-server: invalid socket address '{value}'");
        std::process::exit(2);
    })
}

fn parse_value(args: &[String], index: &mut usize, flag: &str) -> String {
    *index += 1;
    match args.get(*index) {
        Some(value) => value.clone(),
        None => {
            eprintln!("fragd-server: {flag} requires a value");
            std::process::exit(2);
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = ServerConfig::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bind" => config.bind = parse_addr(&parse_value(&args, &mut i, "--bind")),
            "--relay-bind" => {
                config.relay_bind = parse_addr(&parse_value(&args, &mut i, "--relay-bind"))
            }
            "--relay-public-host" => {
                config.relay_public_host = Some(parse_value(&args, &mut i, "--relay-public-host"))
            }
            "--relay-public-port" => {
                let raw = parse_value(&args, &mut i, "--relay-public-port");
                config.relay_public_port = Some(raw.parse().unwrap_or_else(|_| {
                    eprintln!("fragd-server: invalid relay public port '{raw}'");
                    std::process::exit(2);
                }));
            }
            "--max-forward" => {
                let raw = parse_value(&args, &mut i, "--max-forward");
                config.max_forward_per_minute = raw.parse().unwrap_or_else(|_| {
                    eprintln!("fragd-server: invalid --max-forward value '{raw}'");
                    std::process::exit(2);
                });
            }
            "-h" | "--help" => usage(),
            other => {
                eprintln!("fragd-server: unknown option '{other}'");
                usage();
            }
        }
        i += 1;
    }

    let relay_public_host = config.relay_public_host.clone();
    let bind = config.bind;
    match start(config).await {
        Ok(server) => {
            println!("FRAGD relay server");
            println!("  signaling : ws://{bind}/ws  (bound {})", server.ws_addr);
            println!(
                "  relay TCP : {}  (bound {})",
                relay_public_host
                    .as_deref()
                    .map(|h| format!("{h}:{}", server.relay_port))
                    .unwrap_or_else(|| format!("{}:{}", server.relay_addr.ip(), server.relay_port)),
                server.relay_addr
            );
            println!("  health    : http://{bind}/healthz");
            println!("Press Ctrl+C to stop.");
            let _ = tokio::signal::ctrl_c().await;
            server.shutdown().await;
        }
        Err(error) => {
            eprintln!("fragd-server: {error}");
            std::process::exit(1);
        }
    }
}
