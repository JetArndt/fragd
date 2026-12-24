use std::time::Duration;

use fragd_proto::{b64_array, ClientMessage, ServerMessage, PROTOCOL_VERSION};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::identity::Identity;
use crate::local::{resolve_local_relay, LocalHost};

type WsSink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>;
type WsSource = SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

#[derive(Clone, Debug)]
pub struct WelcomeInfo {
    pub relay_host: String,
    pub relay_port: u16,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum WsEvent {
    Connecting,
    Up {
        welcome: WelcomeInfo,
        out: mpsc::UnboundedSender<ClientMessage>,
    },
    Down {
        error: Option<String>,
    },
    Message(ServerMessage),
}

pub async fn run_ws_loop(
    identity: Identity,
    url: String,
    local: bool,
    local_allow_host: bool,
    events: mpsc::UnboundedSender<WsEvent>,
) {
    let mut backoff = Duration::from_millis(500);
    let mut local_host: Option<LocalHost> = None;
    loop {
        if events.send(WsEvent::Connecting).is_err() {
            return;
        }
        let current_url = if local {
            match resolve_local_relay(&mut local_host, local_allow_host).await {
                Ok(resolved) => resolved,
                Err(message) => {
                    if events
                        .send(WsEvent::Down {
                            error: Some(message),
                        })
                        .is_err()
                    {
                        return;
                    }
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(8));
                    continue;
                }
            }
        } else {
            url.clone()
        };

        let result = connect_once(&identity, &current_url, &events).await;
        if local {
            // Re-run discovery/election after any disconnect. If we were the
            // host this drops the embedded relay so another device can take
            // over (or we bind it again cleanly on the next attempt).
            local_host = None;
        }
        match result {
            Ok(()) => {
                if events
                    .send(WsEvent::Down {
                        error: Some("Relay connection closed.".to_string()),
                    })
                    .is_err()
                {
                    return;
                }
                backoff = Duration::from_millis(500);
            }
            Err(message) => {
                if events
                    .send(WsEvent::Down {
                        error: Some(message),
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(8));
    }
}

async fn connect_once(
    identity: &Identity,
    url: &str,
    events: &mpsc::UnboundedSender<WsEvent>,
) -> Result<(), String> {
    let (ws, _) = timeout(Duration::from_secs(12), connect_async(url))
        .await
        .map_err(|_| "Relay connection timed out.".to_string())?
        .map_err(|_| "Cannot reach the relay.".to_string())?;
    let (mut sink, mut source) = ws.split();

    let challenge = next_server_message(&mut source, Duration::from_secs(10)).await?;
    let challenge_nonce = match challenge {
        ServerMessage::Challenge { nonce } => {
            let bytes: [u8; 32] =
                b64_array(&nonce, "registration challenge").map_err(|e| e.to_string())?;
            bytes.to_vec()
        }
        ServerMessage::Error { message, .. } => return Err(message),
        _ => return Err("Relay sent an unexpected greeting.".to_string()),
    };

    let hello = ClientMessage::Hello {
        v: PROTOCOL_VERSION,
        code: identity.code().to_string(),
        identity_pub: identity.identity_public_b64(),
        static_pub: identity.static_public_b64(),
        sig: identity.registration_signature(&challenge_nonce),
    };
    send_client_message(&mut sink, &hello).await?;

    let welcome = loop {
        match next_server_message(&mut source, Duration::from_secs(10)).await? {
            ServerMessage::Welcome {
                v,
                code,
                relay_host,
                relay_port,
                ..
            } => {
                if v != PROTOCOL_VERSION {
                    return Err("Relay uses an unsupported protocol version.".to_string());
                }
                if code != identity.code() {
                    return Err("Relay assigned an unexpected device code.".to_string());
                }
                break WelcomeInfo {
                    relay_host,
                    relay_port,
                };
            }
            ServerMessage::Error { message, .. } => return Err(message),
            _ => {}
        }
    };

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientMessage>();
    if events
        .send(WsEvent::Up {
            welcome,
            out: out_tx,
        })
        .is_err()
    {
        return Ok(());
    }

    let mut keepalive = interval(Duration::from_secs(20));
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Skip);
    keepalive.tick().await;

    loop {
        tokio::select! {
            incoming = source.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ServerMessage>(text.as_str()) {
                            Ok(message) => {
                                if events.send(WsEvent::Message(message)).is_err() {
                                    return Ok(());
                                }
                            }
                            Err(_) => return Err("Relay sent an unreadable message.".to_string()),
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Ok(message) = serde_json::from_slice::<ServerMessage>(&bytes) {
                            if events.send(WsEvent::Message(message)).is_err() {
                                return Ok(());
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        sink.send(Message::Pong(payload))
                            .await
                            .map_err(|_| "Relay connection was interrupted.".to_string())?;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Err("Relay connection closed.".to_string());
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => return Err("Relay connection was interrupted.".to_string()),
                }
            }
            outgoing = out_rx.recv() => {
                match outgoing {
                    Some(message) => send_client_message(&mut sink, &message).await?,
                    None => return Ok(()),
                }
            }
            _ = keepalive.tick() => {
                send_client_message(&mut sink, &ClientMessage::Ping).await?;
            }
        }
    }
}

async fn send_client_message(sink: &mut WsSink, message: &ClientMessage) -> Result<(), String> {
    let json = serde_json::to_string(message).map_err(|e| format!("Encode message: {e}"))?;
    sink.send(Message::Text(json.into()))
        .await
        .map_err(|_| "Relay connection was interrupted.".to_string())
}

async fn next_server_message(
    source: &mut WsSource,
    wait: Duration,
) -> Result<ServerMessage, String> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("Relay did not respond in time.".to_string());
        }
        let frame = timeout(remaining, source.next())
            .await
            .map_err(|_| "Relay did not respond in time.".to_string())?;
        match frame {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str::<ServerMessage>(text.as_str())
                    .map_err(|_| "Relay sent an unreadable message.".to_string());
            }
            Some(Ok(Message::Binary(bytes))) => {
                return serde_json::from_slice::<ServerMessage>(&bytes)
                    .map_err(|_| "Relay sent an unreadable message.".to_string());
            }
            Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_))) | None => {
                return Err("Relay closed the connection during registration.".to_string());
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) => return Err("Relay connection was interrupted.".to_string()),
        }
    }
}
