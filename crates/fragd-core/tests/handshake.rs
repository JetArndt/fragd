use fragd_core::transport::{noise_initiator, noise_responder};
use fragd_core::Identity;
use tempfile::tempdir;
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn handshake_rejects_a_peer_that_does_not_match_the_requested_code() {
    let root = tempdir().unwrap();
    let initiator_identity = Identity::load_or_create(&root.path().join("initiator")).unwrap();
    let responder_identity = Identity::load_or_create(&root.path().join("responder")).unwrap();
    let wrong_code = if responder_identity.code() == "000000" {
        "zzzzzz".to_string()
    } else {
        "000000".to_string()
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let responder_for_task = responder_identity.clone();
    let expected_initiator = initiator_identity.code().to_string();
    let responder = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        noise_responder(
            stream,
            &responder_for_task,
            &expected_initiator,
            "Responder",
        )
        .await
    });

    let stream = TcpStream::connect(address).await.unwrap();
    let result = noise_initiator(stream, &initiator_identity, &wrong_code, "Initiator").await;
    let error = match result {
        Ok(_) => panic!("handshake must fail when the peer does not match the expected code"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("identity mismatch"),
        "unexpected handshake error: {error}"
    );

    // The responder sees the aborted handshake and must not produce a channel.
    assert!(responder.await.unwrap().is_err());
}

#[tokio::test]
async fn handshake_accepts_matching_identities_and_exchanges_frames() {
    let root = tempdir().unwrap();
    let initiator_identity = Identity::load_or_create(&root.path().join("initiator-ok")).unwrap();
    let responder_identity = Identity::load_or_create(&root.path().join("responder-ok")).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let responder_for_task = responder_identity.clone();
    let expected_initiator = initiator_identity.code().to_string();
    let responder = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (mut channel, peer) = noise_responder(
            stream,
            &responder_for_task,
            &expected_initiator,
            "Responder",
        )
        .await?;
        let message = channel.recv_frame().await?;
        channel.send_frame(b"pong").await?;
        Ok::<_, fragd_core::CoreError>((peer, message))
    });

    let stream = TcpStream::connect(address).await.unwrap();
    let (mut channel, peer) = noise_initiator(
        stream,
        &initiator_identity,
        responder_identity.code(),
        "Initiator",
    )
    .await
    .unwrap();
    assert_eq!(peer.code, responder_identity.code());
    assert_eq!(peer.name, "Responder");
    channel.send_frame(b"ping").await.unwrap();
    assert_eq!(channel.recv_frame().await.unwrap(), b"pong");

    let (responder_peer, message) = responder.await.unwrap().unwrap();
    assert_eq!(responder_peer.code, initiator_identity.code());
    assert_eq!(responder_peer.name, "Initiator");
    assert_eq!(message, b"ping");
}
