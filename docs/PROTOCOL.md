# FRAGD wire protocol (version 1)

This document describes protocol version 1 as implemented by `crates/fragd-proto`, `crates/fragd-core`
and `crates/fragd-server`.

## Conventions

- Text protocols are UTF-8 JSON. Unknown fields are ignored by serde unless noted.
- Binary values (keys, signatures, nonces, hashes, tokens) are encoded with **base64url without padding**
  (`URL_SAFE_NO_PAD`) unless they appear as raw bytes inside the relay preamble or Noise payloads.
- Request/transfer ids are 16 random bytes encoded as 32 lowercase hexadecimal characters.
- Timestamps are Unix seconds (`u64`).
- Character counts/limits refer to UTF-8 bytes unless stated otherwise.
- Capability constants:

| Constant | Value |
| --- | --- |
| `PROTOCOL_VERSION` | `1` |
| Device code length / space | 6 characters, 36^6 values, alphabet `0-9a-z` |
| `MAX_FILES` | 2,000 |
| `MAX_FILE_SIZE` | 1 TiB (`1 << 40`) |
| `MAX_TOTAL_SIZE` | 4 TiB (`4 << 40`) |
| `MAX_FILE_NAME_LEN` | 255 bytes (sender local names are sanitized/truncated to 160 bytes) |
| `MAX_SIGNAL_BYTES` | 1 MiB serialized payload |
| `REQUEST_MAX_AGE_SECS` | 600 seconds |
| `REQUEST_FUTURE_SKEW_SECS` | 120 seconds |
| Noise protocol name | `Noise_XX_25519_ChaChaPoly_BLAKE2s` |
| Transfer chunk plaintext | 56 KiB (`57,344` bytes) |
| Max plaintext per secure frame | 60,000 bytes |
| Raw frame length prefix | `u16` big-endian (1..=65,535) |

## Identity and codes

```
code = base36_6( u32be( BLAKE3::derive_key("FRAGD device code v1", identity_pub)[0..4] ) mod 36^6 )
```

The base36 encoding uses `0-9` then `a-z`, zero-padded to six characters. Input codes are lowercased and
trimmed; anything other than exactly six `[a-z0-9]` characters is invalid.

Keys:

- `identity`: Ed25519 key pair. The 32-byte public key is the long-term identity.
- `static`: X25519 key pair used as the Noise static key.

Signature contexts (domain separation strings are literal bytes, `||` is concatenation):

| Purpose | Signed bytes | Algorithm |
| --- | --- | --- |
| Static key binding | `"FRAGD static key binding v1\n" || static_pub` | Ed25519 |
| Registration | `"FRAGD register v1\n" || nonce[32] || identity_pub[32] || static_pub[32]` | Ed25519 |
| Transfer request | `"FRAGD transfer request v1\n" || serde_json(RequestBody)` | Ed25519 |

`serde_json(RequestBody)` is the compact serialization of the struct with fields in declaration order
(no whitespace). The signature is therefore verified over the exact JSON bytes reconstructed from the
parsed fields, not over the received envelope text.

On disk (`identity.json`, version 1) only the two private keys are stored. Public keys, binding signature
and code are derived on load. On Unix the file is created with mode `0600`.

## Signaling: WebSocket

Endpoint: `GET /ws` (also `/`). `GET /healthz` is a plain health endpoint returning `ok fragd-relay`; the
`fragd-relay` marker lets LAN clients recognize a FRAGD host during subnet scanning. WebSocket messages are
text JSON. The server also accepts binary JSON frames and WebSocket Ping/Pong control frames.

### Registration

Server → client immediately after upgrade:

```json
{ "type": "challenge", "nonce": "<base64url 32 random bytes>" }
```

Client → server (within 10 seconds):

```json
{
  "type": "hello",
  "v": 1,
  "code": "k7m2x9",
  "identity_pub": "<base64url 32 bytes>",
  "static_pub": "<base64url 32 bytes>",
  "sig": "<base64url 64-byte Ed25519 signature of registration bytes>"
}
```

Server verifies signature, code derivation and version. On success it queues `welcome` for the connection
before inserting it into the routing table, then sends:

```json
{
  "type": "welcome",
  "v": 1,
  "code": "k7m2x9",
  "relay_host": "relay.example.com",
  "relay_port": 8788,
  "server_time": 1760000000
}
```

`relay_host` is `--relay-public-host` when configured, otherwise the host part of the HTTP `Host` header
(port stripped, including bracketed IPv6). `relay_port` is `--relay-public-port` or the actual bound relay
port.

Registration failures are sent as an `error` and the connection is closed by the server. Error codes:

| Code | Meaning |
| --- | --- |
| `registration_failed` | Missing/invalid hello, bad signature, unsupported version or code mismatch. |
| `already_connected` | This identity/code is already online (another instance uses the same data folder). |
| `code_collision` | A different identity is already online with this code. |
| `server_full` | The relay reached its configured `max_clients` limit. |

The code in `hello` is never accepted as an arbitrary value: the server normalizes it and recomputes
`code_from_identity(identity_pub)`; a mismatch rejects registration. Sending a second `hello` on an already
registered connection returns `bad_message` and does not change the routing entry.

The server removes the routing entry when the socket closes, and expires idle connections after about 55
seconds without any incoming frame. Clients send an application-level Ping every 20 seconds.

### Forwarding signals

After registration, either side may send:

```json
{
  "type": "forward",
  "to": "k7m2x9",
  "payload": { "kind": "accept", "request_id": "…", "candidates": [], "relay_token": "…" }
}
```

The server:

1. applies a per-connection limit (default 120 forwards per 60-second window, reset when the window elapses);
2. normalizes/validates the destination code and rejects self-forwarding;
3. rejects payloads serialized larger than `MAX_SIGNAL_BYTES`;
4. for `kind: "request"`, verifies the envelope signature, checks `from` matches the authenticated
   connection, `to` matches the normalized destination, and freshness (`created_at` within
   now + 120 s / now − 600 s);
5. for `kind: "request"`, enforces a **five-second cooldown per authenticated sender code** (shared across
   reconnects, independent of the per-connection forward counter). A too-early request returns
   `error { code: "rate_limited", request_id }` and is not routed;
6. routes `{ "type": "forward", "from": "<sender code>", "payload": <payload> }` to the target's queue, or
   returns an `error` to the sender if the target is offline.

Recipients independently enforce a five-second cooldown per sender code and hold at most 12 unaccepted
incoming requests; extras are answered with a `cancel` signal and never reach the UI or popup.

Signals (the `payload` object, tagged by `kind`):

```json
{ "kind": "request", "envelope": { /* RequestEnvelope, see below */ } }
{ "kind": "accept", "request_id": "…", "candidates": [{ "host": "192.168.1.4", "port": 51423 }], "relay_token": "<base64url 32 bytes>" }
{ "kind": "decline", "request_id": "…" }
{ "kind": "cancel", "request_id": "…", "reason": "optional text" }
```

`accept` is not signed and `candidates` is only meaningful from the peer that received the request. The
sender validates `request_id` + authenticated transport `from` + `valid_candidates` (1..=32 IP literal hosts
with non-zero ports) + a 32-byte relay token before acting. Ultimately the Noise handshake authenticates the
peer identity; a tampered accept can at worst cause a failed attempt.

Server → client error frame:

```json
{ "type": "error", "code": "offline", "message": "Device abc123 is not online.", "request_id": "…" }
```

`request_id` is present when the error refers to a forwarded signal. Error codes produced by the server:
`offline`, `rate_limited`, `invalid_request`, `too_large`, `bad_message`; plus registration errors above
(`registration_failed`, `already_connected`, `code_collision`, `server_full`).

Keepalive:

```json
{ "type": "ping" }   // client → server
{ "type": "pong" }   // server → client
```

The client ignores `pong` for state; it only proves liveness to the server.

### Request envelope

```json
{
  "v": 1,
  "request_id": "0123456789abcdef0123456789abcdef",
  "from": "k7m2x9",
  "to": "a1b2c3",
  "created_at": 1760000000,
  "sender_name": "Alice's laptop",
  "files": [{ "name": "report.pdf", "size": 123456 }],
  "total_size": 123456,
  "identity_pub": "<base64url 32 bytes>",
  "static_pub": "<base64url 32 bytes>",
  "static_sig": "<base64url 64 bytes>",
  "sig": "<base64url 64-byte Ed25519 signature of transfer request bytes>"
}
```

Field validation on both server and recipient:

- `v == 1`; ids are 32 lowercase hex; `from`/`to` are valid codes and differ;
- `sender_name` at most 64 characters and no control characters;
- 1..=2,000 files; each name 1..=255 bytes, not `.`/`..`, no `/`, `\`, NUL or control characters; sizes
  within limits; `total_size` equals the checked sum;
- `code_from_identity(identity_pub) == from`;
- `static_sig` verifies the static binding for `identity_pub`/`static_pub`;
- `sig` verifies over the body.

The recipient additionally checks `body.to == own code`, `body.from == forward.from`, freshness, and ignores
duplicate request ids. Expired requests are answered with a `cancel` signal (`reason: "Request expired"`).
An **accept** received later does not re-check age: the request was fresh when the user saw it, and user
decision time is not limited.

File names in the envelope are metadata/display names only. They never contain paths, and the receiver
sanitizes them again before creating any file.

## LAN discovery (local mode)

Local mode is a convenience layer in front of the same WebSocket signaling protocol:

- UDP port `8789`. Clients send `FRAGD_DISCOVER_V1` to `255.255.255.255`, each non-loopback IPv4 interface's
  subnet broadcast address, and `127.0.0.1` (useful when several apps run on one machine).
- The relay host listens on `0.0.0.0:8789` and replies unicast:
  `FRAGD_RELAY_V1 <ws_port> <relay_port>` (normally `FRAGD_RELAY_V1 8787 8788`).
- If no UDP reply arrives within about 0.7 s, the client scans its local IPv4 `/24` (per non-loopback
  interface, plus the default-route local address) and sends `GET /healthz` to TCP port `8787`. A host
  answers `200` with the body `ok fragd-relay`; the client then uses `ws://<that-ip>:8787/ws`. This
  fallback makes discovery work when UDP broadcast/multicast is filtered, which is common on Android and
  guest Wi-Fi.
- The client connects to `ws://<reply-source-ip>:<ws_port>/ws` and then follows the normal registration
  and signaling protocol above. The embedded relay uses the standard server ports 8787 (WebSocket) and
  8788 (relay TCP); if they are occupied, the instance that cannot bind waits for discovery instead.
- Only host-capable instances (desktop/CLI) start a relay. Android sets `local_allow_host = false` and is a
  pure client, so a phone and a PC on the same LAN always meet on the PC-hosted relay.
- Discovery replies and `/healthz` responses are unauthenticated hints only: peer authentication still
  happens through registration and the Noise handshake, so a forged reply cannot impersonate a peer or
  decrypt traffic.

## Relay transport

The relay TCP endpoint is advertised in `welcome`. A client connects and immediately writes a fixed 38-byte
preamble:

| Offset | Size | Content |
| --- | --- | --- |
| 0 | 4 | ASCII magic `FRGD` |
| 4 | 1 | Relay protocol version `1` |
| 5 | 1 | Role: `0` initiator (sender), `1` responder (recipient) |
| 6 | 32 | Random one-time relay token (raw bytes; sent base64url in `accept`) |

The server reads the preamble with a 5-second timeout. A coordinator task (single owner of the pending map)
pairs streams with the same token and opposite roles, removes both from the pending map, and copies bytes
bidirectionally with `copy_bidirectional`. Unpaired entries expire after 90 seconds. A duplicate token+role
replaces the older pending stream. The relay never parses anything after the preamble.

After the preamble, the two peers speak the Noise handshake and secure framing directly through the relay.
The server cannot decrypt, inject or undetectably alter data because the Noise session is end-to-end.

```
client A ── preamble(token, initiator) ──► relay ◄── preamble(token, responder) ── client B
client A ◄═══════════════ raw TCP byte pipe ═══════════════════════════════════════► client B
                         Noise XX + transport frames inside
```

## Direct transport

The recipient binds `0.0.0.0:0` only after local acceptance and advertises candidate IPv4 addresses:

1. `FRAGD_ANNOUNCE_ADDR` if configured and a valid IP literal;
2. non-loopback, non-link-local IPv4 interface addresses (from `if-addrs`);
3. `127.0.0.1` (same-machine testing).

At most 12 candidates are advertised. The sender tries each candidate with a 900 ms TCP connect timeout,
then runs the Noise initiator with a 6-second timeout. If no candidate authenticates, it connects to the
relay with a 5-second connect timeout, writes the preamble, and runs the Noise initiator with a 6-second
timeout.

The recipient races its listener loop against the relay connection attempt. Each accepted LAN connection
gets its own responder handshake task with a 6-second timeout, so a stalled connection cannot block other
attempts. A failed/unauthenticated direct handshake is ignored. The relay handshake attempt uses a 20-second
timeout (to allow the sender to finish candidate attempts). If the relay attempt has failed, the recipient
keeps waiting only 4 more seconds for a direct handshake, capped by a 30-second overall connect deadline.
The first fully authenticated channel wins; the listener and relay tasks are aborted.

Candidates are plain IP literals (IPv4 or IPv6 text, no hostnames) and ports; hostnames are rejected.

## Noise handshake

Suite: `Noise_XX_25519_ChaChaPoly_BLAKE2s`, local static key = the X25519 key from the identity.

Raw frame = 2-byte big-endian length + payload. Handshake messages:

1. Initiator → responder: `e` (empty payload).
2. Responder → initiator: `e, ee, s, es`; payload = responder identity bundle.
3. Initiator → responder: `s, se`; payload = initiator identity bundle.

Identity bundle (JSON):

```json
{
  "v": 1,
  "identity_pub": "<base64url 32 bytes>",
  "static_pub": "<base64url 32 bytes>",
  "static_sig": "<base64url 64 bytes>",
  "name": "Device name (cosmetic, max 48 chars after sanitizing)",
  "platform": "windows"
}
```

`platform` is optional and cosmetic (`std::env::consts::OS` on the sending device, sanitized to lowercase
ASCII letters/digits/`_`/`-`, max 16 chars: typically `windows`, `linux`, `macos`, `android`, `ios`). It is
used together with `name` to label the peer's card in **Latest Transfers** after a completed transfer; it
does not affect authentication. Older peers that omit it simply produce a generic PC label.

Verification on each side after obtaining the remote static key from Noise:

- bundle `static_pub` equals the Noise remote static key;
- `static_sig` verifies under `identity_pub` for the static binding context;
- `code_from_identity(identity_pub)` equals the expected peer code:
  - sender expects the recipient code the user typed;
  - recipient expects the sender code from the verified request envelope.

Any failure aborts the handshake. Because the identity bundle travels in message 2 (responder) and message 3
(initiator), the initiator verifies the responder before sending message 3; on mismatch the responder sees
an aborted handshake. Ephemeral keys provide forward secrecy for the session; identities are not rotated.

After the handshake, both sides switch to Noise transport mode. Each frame is `u16be(ciphertext_len) ||
ciphertext`; plaintext frames are limited to 60,000 bytes and ciphertext frames to 65,535 bytes (ChaChaPoly
tag adds 16 bytes).

## Transfer stream (inside Noise transport)

All plaintext frames begin with a one-byte tag.

| Tag | Name | Payload |
| --- | --- | --- |
| `0x01` | `HEADER` | JSON `{ "v": 1, "request_id": "…", "files": [...], "total_size": N }` |
| `0x02` | `CHUNK` | File bytes, at most 56 KiB; sequential within the current file |
| `0x03` | `FILE_END` | 32-byte BLAKE3 digest of the current file |
| `0x04` | `FILE_ACK` | Empty; receiver → sender after verified flush + rename |
| `0x05` | `TRANSFER_END` | Empty; sender → receiver after the last file ack |
| `0x06` | `TRANSFER_ACK` | Empty; receiver → sender after the last file |
| `0x07` | `ERROR` | UTF-8 message (trimmed to 300 characters before sending) |
| `0x08` | `CANCEL` | Empty; treated as cancellation (currently only handled, not emitted by the core sender) |

Sequence:

1. Sender sends `HEADER`. Receiver compares `v`, `request_id`, `files` (exact names, sizes, order) and
   `total_size` with the request the user approved. Mismatch → `ERROR` and abort.
2. For each file in order:
   - sender opens the local file, checks its current size equals the declared size, sends `CHUNK` frames
     covering exactly that many bytes, updating a BLAKE3 hasher; if the file shrinks/grows, it sends `ERROR`;
   - sender sends `FILE_END || digest`;
   - receiver checks the offset equals the declared size and the digest matches; it flushes the temp file,
     renames it to the sanitized unique final name, and sends `FILE_ACK`; on any failure it sends `ERROR`;
   - sender waits for `FILE_ACK` (or `ERROR`/`CANCEL`) before reading the next file.
3. After the last file, sender sends `TRANSFER_END` and waits for `TRANSFER_ACK`.
4. `completed` is reported to the UI only after the relevant acknowledgement.

The receiver's header mismatch test protects against a sender changing the file list after acceptance. No
path ever crosses this stream.

## Limits and timeouts summary

| Item | Value |
| --- | --- |
| WebSocket registration timeout (server, client) | 10 s |
| WebSocket max message/frame | `MAX_SIGNAL_BYTES + 8 KiB` |
| Server idle disconnect | ~55 s without inbound frames |
| Client keepalive Ping | every 20 s |
| Client reconnect backoff | 0.5 s, 1 s, 2 s, 4 s, 8 s (reset after a successful registration) |
| WebSocket connect timeout | 12 s |
| Direct connect timeout per candidate | 900 ms |
| Direct Noise handshake timeout | 6 s |
| Relay connect timeout | 5 s |
| Relay initiator Noise timeout | 6 s |
| Relay responder Noise timeout | 20 s |
| Recipient total connect deadline | 30 s |
| Transfer frame inactivity timeout (send or receive) | 30 s |
| Relay pending TTL | 90 s |
| Relay preamble read timeout | 5 s |
| Request freshness (server and recipient) | age ≤ 600 s, future skew ≤ 120 s |
| Server forward rate limit | 120 per 60 s per connection (configurable) |
| Transfer request cooldown | 5 s per device code: sender engine, relay, and recipient each enforce it |
| Pending incoming requests per recipient | 12 unaccepted requests |
| Concurrent direct Noise handshakes | 32 per temporary listener |
| Pending unpaired relay streams | 4,096 (globally, with 90 s TTL eviction) |
| Registered clients per relay | 10,000 by default (`ServerConfig::max_clients`) |
| C bridge event queue cap | 4,096 hints (oldest dropped) |

## Compatibility

Version 1 is the only version implemented. `hello`, `welcome`, request envelopes, transfer headers and
identity bundles carry explicit version fields. Unknown versions or malformed values are rejected rather
than guessed. Any future incompatible change should bump the relevant version fields or add a new signaling
path; there is no silent downgrade.
