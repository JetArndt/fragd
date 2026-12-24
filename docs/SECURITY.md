# Security notes

FRAGD handles files from other people, so its security properties and their limits should be explicit.

## Reporting

Please report suspected vulnerabilities privately to the Zeax maintainers (for example through a private
security advisory on the project's source host) before public disclosure. Include the affected component,
reproduction steps, protocol version/commit and impact. Avoid attaching real personal files.

## Assets and adversaries

Assets:

- confidentiality and integrity of file contents and file metadata in transit;
- the user's filesystem: no writes, reads or deletes outside what the local user explicitly approved;
- the device's long-term identity key and stable device code;
- availability of the local device and its network.

Adversaries considered:

1. **Passive network attacker** on the signaling, direct or relay path.
2. **Malicious or curious relay operator** who routes signaling and may pair or observe relay streams.
3. **Malicious remote peer** who sends crafted requests, file names, sizes, frames or handshake data.
4. **Unauthenticated LAN attacker** connecting to a listening port during an accepted transfer.
5. **Local unprivileged attacker** on the same machine (limited; see below).

## Controls

### Identity and authentication

- Long-term Ed25519 identity; public code = 6 base36 chars from BLAKE3 of the identity key.
- Noise XX static key is X25519 and is signed by the Ed25519 identity (`"FRAGD static key binding v1\n"`).
- Registration to the relay requires an Ed25519 signature over a fresh server nonce plus both public keys;
  the relay checks code derivation and signature.
- Direct and relay handshakes verify that the peer's Noise remote static key matches the bundle and that the
  bundle's identity derives the exact expected device code. This prevents the relay from redirecting a
  connection to a different identity without detection.
- Transfer requests are Ed25519-signed over identity, codes, timestamp, sender name, file metadata, and the
  static key binding. The relay verifies them before routing; the recipient verifies them again. The
  authenticated relay connection's `from` must equal the signed `from`.

### Confidentiality and integrity in transit

- File data, headers, file names and control frames travel inside
  `Noise_XX_25519_ChaChaPoly_BLAKE2s` transport messages. Each frame is authenticated-encrypted and strictly
  ordered by the transport nonce sequence.
- Ephemeral X25519 keys in XX give forward secrecy for a session. There is no post-compromise ratchet and no
  identity rotation.
- Each file has a BLAKE3 digest inside the encrypted stream and an acknowledgement only after the recipient
  flushes and renames it. A second BLAKE3 check is unnecessary because ChaChaPoly already authenticates
  frames; the digest protects against implementation/file-read errors and makes per-file completion explicit.
- Relay payloads never include keys; the relay only translates a 38-byte preamble into a byte pipe.
- Request envelopes and authorization decisions are bound to unguessable 128-bit ids. Replays of old
  requests are rejected by timestamp freshness (10 minutes) and duplicate-id checks.

### Consent and filesystem containment

- No direct/relay listener or data channel exists for a request before the local user presses **Accept**.
- The engine never asks the OS to write anything on receiving a request; it only records metadata in memory
  and displays it. The destination folder is created lazily during the transfer, after the handshake and
  header check.
- Sender-supplied file names are validated (no `/`, `\`, NUL, control chars, `.`/`..`) and then sanitized again
  on the receiver: path separators and reserved characters are replaced, trailing dots/spaces removed,
  Windows reserved device names (`CON`, `NUL`, `COM1`, …) prefixed, length bounded, and uniqueness enforced
  case-insensitively. Only a single path component is ever joined to the chosen destination folder.
- The transfer header must equal the request metadata the recipient approved. A sender cannot add files,
  rename them or enlarge them after acceptance.
- Files are written to `.fragd-<id8>-<index>.part` temporary files and renamed only after exact-size and
  checksum verification. A drop guard removes temp and already-finalized files from this transfer on error,
  cancellation, or dropped future. Existing files at the destination are never overwritten; a ` (n)` suffix
  is added instead.
- The CLI prompts before accepting unless the user explicitly passes `--yes`; the desktop UI has no
  auto-accept path.
- File paths from the sender are never serialized. The sender's local paths are used only locally to read
  the files the local user picked.

### Bounds and abuse resistance

- Limits: 2,000 files, 1 TiB/file, 4 TiB/transfer, 1 MiB signaling payload, 60,000-byte plaintext frames,
  1..=32 IP-literal candidates, 32-byte relay tokens, 55-second idle server sockets, per-connection forwarding
  rate limit (120/min default), C bridge queue cap 4,096.
- Anti-spam limits: **one request per device every 5 seconds**, enforced independently in the sender engine,
  at the relay (keyed by the authenticated code and therefore not reset by reconnecting), and at the
  recipient (per peer); at most 12 unaccepted incoming requests; at most 32 concurrent direct Noise
  handshakes per temporary listener; at most 4,096 unpaired relay TCP streams (90 s TTL); at most 10,000
  registered clients (configurable).
- Identity/code immutability: the code is recomputed from the Ed25519 key on registration and on every
  handshake/request check. The relay never accepts a client-chosen code, rejects a second online connection
  for a code (`already_connected`/`code_collision`), ignores re-registration on an existing socket, and the
  client engine never rotates its identity while `identity.json` exists. A remote user cannot change another
  device's code.
- The relay validates request envelopes before forwarding and returns explicit errors for malformed input.
- Direct listener accept loop spawns per-connection handshake tasks with a 6-second timeout, so one stalled
  connection cannot block other attempts; the listener is aborted after the transfer connects or fails.
- Incoming file writes check every chunk against the declared size before writing beyond it. A sender cannot
  make the receiver write more bytes than the approved metadata.
- Serde deserialization and explicit validation guard all wire messages. The protocol, core and server
  crates contain no `unsafe` code. `unsafe` is confined to the small FFI crate (checked pointer/FFI
  boundaries) and the vendored C/C++ host code.

### Transport and relay deployment

- Use `wss://` (TLS) for signaling in any untrusted network. Signaling payloads are signed but not
  application-layer encrypted, so `ws://` exposes codes, request timing, file names and sizes to a network
  observer. File bytes remain end-to-end encrypted either way.
- Run the relay as an unprivileged user, expose only the signaling port behind TLS and the relay TCP port,
  and monitor logs/bandwidth. The relay keeps all state in memory and has no database.
- The relay's `--relay-public-host` should be set when running behind a TLS reverse proxy so clients receive
  the correct relay address.

## Security review and hardening (current milestone)

A focused review of the engine, relay, C ABI/C bridge, native host and web UI was performed for this
milestone. No memory-safety flaw was found in the Rust networking/parsing paths (no `unsafe` outside the
small checked FFI boundary), and the existing controls (signed envelopes, Noise identity binding, path
sanitization, escaped UI rendering) held. The following abuse/robustness gaps were identified and fixed:

| Finding | Fix |
| --- | --- |
| A user (or modified client) could send many transfer requests in quick succession, causing repeated popups. | Five-second request cooldown in the sender engine, at the relay keyed by authenticated code, and at the recipient per peer; server keyed cooldown survives reconnect. |
| Many different senders could pile up unaccepted requests. | Recipient caps unaccepted incoming requests at 12 and rejects extras with `cancel` without showing them. |
| A modified client could hammer the relay with requests from one device by reconnecting. | Relay cooldown map is keyed by device code, not connection, and survives reconnects; existing per-connection forward limit remains. |
| The temporary direct listener spawned an unbounded handshake task per TCP connection. | Bounded by a 32-permit semaphore; excess LAN connections are dropped. |
| A flood of unpaired relay TCP connections could grow the pending map without bound. | Hard cap of 4,096 pending streams plus existing 90 s TTL cleanup; excess streams are closed. |
| Unbounded registrations could exhaust relay memory. | Registered-client cap (10,000 default) with `server_full` error. |
| Device code reassignment or re-registration over an existing socket. | Confirmed rejected by identity-derived code verification and `already_connected`/`code_collision` logic; added a unit test proving a registration signature cannot be replayed for a different code, identity or nonce. |
| `wss://`/browser hand-off from the web UI could become an open redirect if the page passed arbitrary URLs to the host. | The bottom-left logo calls a native binding with a URL fixed in native code (`https://github.com/JetArndt/fragd`); no URL argument crosses the boundary. |
| Card color/font values rendered in inline styles could inject CSS if unvalidated. | Colors must match `#rrggbb` (checked in both Rust and JS), fonts come from a fixed key map, platform labels from a fixed switch; names/codes are HTML-escaped. |
| Popup content or native text could be spoofed/formatted by remote names. | Win32 popup uses fixed fonts/colors and ellipsized `DrawTextW` with `DT_NOPREFIX`; UI uses `textContent`/escaping; no HTML or command execution from remote input. |

Residual risks that are design-level rather than bugs remain documented below (short-code grinding by a
malicious relay, active relay availability/metadata, no NAT traversal, local compromise).

## Local LAN mode

The default desktop and Android mode is LAN-only: UDP discovery on 8789 with a TCP port 8787 `/24` scan
fallback, and an embedded relay on TCP 8787/8788 hosted by a PC. Android is client-only
(`local_allow_host = false`) and never hosts a relay. Consequences:

- No public IP, DNS, TLS certificate or internet relay is required; the relay is reachable only from the
  local network interfaces. LAN traffic does not leave the network.
- Anyone on the same LAN can still reach the discovery/WS/relay ports while a host is active. Registration,
  signed requests, Noise peer authentication, explicit Accept, rate limits and request caps remain in force
  exactly as in remote mode. A hostile LAN device cannot write files without Accept.
- A hostile LAN device can send discovery replies or answer the `/healthz` scan probe; clients simply
  connect to the first valid reply and then enforce normal registration and handshake authentication.
  Wrong relays cannot forge peers or decrypt data. The subnet scan only sends `GET /healthz` to port 8787
  on local addresses; it does not transmit file data or credentials.
- UDP broadcast may be filtered on guest/client-isolated networks; the `/24` health scan covers broadcast
  filtering on a normal subnet. If the network blocks all peer TCP too (client isolation/VLANs), transfers
  cannot happen until a reachable relay is supplied via `--server`.
- If the hosting PC sleeps or closes, connected peers disconnect; waiting/pending requests fail and active
  transfers abort. Reconnecting PC instances re-run discovery and elect a new host; Android clients keep
  retrying until a PC host is found.
- The relay TCP port has no relay-token authentication yet (the token is chosen by the recipient). On a
  trusted home LAN this is an acceptable local-only tradeoff; before exposing the relay to the internet,
  add server-issued relay tokens and per-IP limits as noted above.
- On Android, received files are written only to the app-specific external Downloads folder
  (`Android/data/org.fragd.app/files/Download/FRAGD`); the system document picker is used for outgoing files
  and selected files are copied to app cache first. No broad storage permission is requested.

## Trust assumptions and known limitations

1. **Six-character code is a short fingerprint (about 31 bits).** The handshake binds the code to the peer's
   identity key, so an honest relay is not trusted for peer authentication and a passive attacker cannot
   impersonate a peer. However, an actively malicious relay or attacker who can substitute signaling could
   grind Ed25519 key pairs offline until one derives the target code (on the order of 2^31 hash/keygen
   attempts) and then attempt a man-in-the-middle. This is inherent to a six-character AnyDesk-style code
   without a trusted directory, a longer fingerprint, or a PAKE. Users with high-assurance needs should
   compare a longer fingerprint out of band (not currently displayed) or use a trusted relay deployment. A
   future version could derive a longer safety number for verification or add an optional longer code.
2. **Active relay is trusted for availability and metadata.** It can drop, delay, rate-limit, observe
   connection timing/IP addresses, and read signaling metadata on `ws://`/terminate TLS on `wss://`. It
   cannot read file contents or forge accepted peer identities without the grinding attack above.
3. **No NAT hole punching.** Direct LAN connections expose the recipient's listening port and local IP
   addresses to other LAN hosts while a transfer is pending/active; candidates are sent to the sender only.
   The listener closes once the first authenticated channel wins or the connect deadline expires. Relay
   transfers hide peer IPs from each other from the relay's perspective but the relay itself sees both IPs.
4. **Silent auto-reconnect vs duplicate instance.** The relay rejects a second connection for the same code,
   so two instances sharing a data folder simply alternate errors/backoff rather than sharing traffic. An
   operator restarting the relay may briefly see `already_connected` until the old server entries clear.
5. **Local compromise is out of scope.** The identity file is protected by OS account permissions (mode 0600
   on Unix; the user's profile ACL on Windows). Malware running as the user can read the identity, modify the
   app, read received files, or drive the UI. The web UI is loaded from local files and the WebView is not a
   security boundary against a compromised local machine. The app does not sandbox the engine or disable
   developer tools unless `--debug` is passed (developer tools are off by default).
6. **Files are plaintext at rest.** FRAGD does not encrypt files after receipt. Destination folders inherit
   the OS's at-rest protections. Use full-disk encryption if that matters.
7. **No code signing, update mechanism or reproducible-build attestation yet.** Distribute binaries over
   trusted channels and verify source/builds where that matters.
8. **Resource exhaustion is only partially mitigated.** A malicious authenticated peer can consume CPU,
   memory and disk up to approved transfer sizes; approvals are explicit. The server has simple rate limiting
   and idle timeouts but no global connection cap or DDoS protection; put it behind ordinary network
   protections in production.
9. **Short replays of signaling.** If an accept/decline/cancel signal is replayed while a matching pending id
   exists, it can affect that pending transfer only. Completed/cancelled/declined transfers cannot be
   resurrected. The worst an unauthenticated network attacker on plain `ws://` could do is inject forged
   signals, which either fail Noise authentication or produce failed connection attempts; it cannot cause
   file content to be written without the local user's approval.
10. **Cancellation race.** If a transfer finishes at the same moment the user cancels, the engine keeps the
    terminal state already recorded; no partial files are left. A cancel signal is best effort on the
    signaling channel; closing the secure socket also aborts the peer's task via I/O failure.

## Hardening checklist for operators

- Serve signaling over `wss://` and keep TLS software patched.
- Run `fragd-server` without root; restrict the relay port to the public internet and signaling to the reverse
  proxy if possible.
- Set `--relay-public-host` and `--relay-public-port` explicitly; verify with `welcome` from a test client.
- Keep per-client rate limits conservative (`--max-forward`).
- Monitor `/healthz`, process liveness, bandwidth and abrupt connection churn.
- Give each device/user its own OS account and data folder; do not share `FRAGD_HOME` between instances.
- Treat "accept" like opening an attachment: inspect the file list and total size in the native popup or
  the app window before accepting. The desktop app always opens the native folder chooser on **Accept**;
  check the destination shown there. The headless CLI keeps its default per-transfer folder unless
  `--save-dir` is passed.

## Verification performed

Automated tests (20) exercise request signature/tamper rejection, registration-proof code/identity/nonce
binding, wrong-code handshake rejection, identity binding verification, recipient-consent gating (no files or
temp files before accept), byte-for-byte multi-chunk and binary transfers, zero-byte files, direct and relay
paths, BLAKE3/ack completion, decline, cancel, offline handling, destination folder selection, the outgoing
five-second request cooldown, persistent device code, and card/edit persistence + input validation. These
tests are not a substitute for an independent security audit; no third-party audit has been performed for
this milestone. Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.
