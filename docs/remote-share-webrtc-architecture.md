# Remote listening over WebRTC v3

The Host chooses tracks from the existing playlist and recommendation machinery. The viewer owns
play, pause and the playback clock. The signaling server carries pairing, presence, metadata,
RPC and directed SDP/ICE messages. Both endpoints keep the configured STUN and authenticated
TURN server groups, including their credentials. ICE policy `all` allows direct candidates
and automatic TURN fallback. The HTTP and signaling services carry no audio payloads.

## Session and timing

- The client keeps its identity across signaling reconnects. An explicit code change creates a new
  identity. The Host serializes start/stop by client and rejects superseded command numbers.
- A new start allocates a publication epoch. Each entry has a zero-based index and an ID scoped to
  that epoch. The Host returns the first entry, then publishes ordered additions in
  `session_playback_updated`. Requests name an epoch, track, segment, bitrate and init requirement.
- The first-slot mirror can warm the first low-rate fragment. Cold starts validate the playable
  credential, file, clip range and gain before publishing. The viewer can request the first
  fragment immediately. Queue extension runs independently.
- The viewer sends `session.next` when its media clock reaches an entry. The Host checks the
  entry against the queue head, commits it once and releases the prefix. A repeated ACK request
  for the current entry leaves recommendation history unchanged.
- `ping` uses the existing RPC route so a matching `pong` traverses the Host. ICE offers and
  answers are sent after installing the local description. Early candidates are partitioned by
  client, generation and revision. Repeated offers use the cached answer.

## Media and flow control

`remote_media.rs` runs the managed FFmpeg binary on the source interval with the Host's gain.
AAC-LC access units have 1,024 samples. A 2,048 ms grid gives 48, 64 and 96 units at 24, 32 and
48 kHz. The two highest rates use 48 kHz. The encoder drops its priming unit. For the terminal window FFmpeg pads to the
requested duration if the decoder reaches the end early, even on an empty seek. A bounded pipe
reader emits the initialization boxes and each complete movie fragment as it arrives. Up to eight
fragments share a process window and four encoders can run concurrently. A waiting request observes
its own fragment through a watch channel. The FIFO store caps retained initialization and media
bytes at 16 MiB. Repair requests consult only that store.

`media_wire.rs` owns the constants and `media_wire.test.rs` owns the byte vectors. After a wire
change, run `node scripts/wire.mjs --sync` in the adjacent viewer repository. The viewer's
architecture check compares that snapshot with this checkout when both repositories are present.

| Offset | Bytes | Big-endian field                      |
| ------ | ----- | ------------------------------------- |
| 0      | 4     | SLH2 magic                            |
| 4      | 4     | Request ID                            |
| 8      | 2     | Zero-based sequence number            |
| 10     | 2     | Data shard count                      |
| 12     | 2     | Parity shard count                    |
| 14     | 1     | Initial send 0 or repair 1            |
| 15     | 1     | End-of-attempt bit 0 and parity bit 1 |
| 16     | 4     | Original byte length                  |

One unordered `slisic.media.v3` channel with zero retransmits carries requests, cancellations,
missing-index lists and self-describing frames. A 1,180-byte payload plus header fits one
1,200-byte SCTP user message. Systematic Cauchy parity uses GF(256) with polynomial 0x11d.
For parity row r and data column c the coefficient is the inverse of r XOR c. The two index sets
are disjoint and every square Cauchy minor is invertible. Any k of k+p shards recover k original
shards. At loss up to 0.2% there is no parity. Higher loss selects 3.2 times loss clamped to
12–28%, rounded up to whole shards. A request has at most 199 data shards and 255 total shards.

`media_writer.rs` reserves a deadline before awaiting an encoder. Pending earlier work blocks
later ordinary sends. Missing-index repairs take precedence. One writer spends a 16-frame
credit batch and waits for the low-water callback at half that amount. Registration happens on
channel open when the underlying SCTP stream exists. The viewer sends up to three missing-index
requests spaced by the estimated round trip plus the reorder guard. The Host retains up to 64
recent request keys until cancellation or eviction. Repair attempts borrow the same entry.

## Verification

Run from the Host repository root with FFmpeg on PATH.

```text
cargo check --locked --manifest-path src-tauri/Cargo.toml --lib
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- domain::media_ domain::remote_ --nocapture
```

The SCTP regression joins two associations with in-memory pipes and drops a single 1,228-byte
DATA packet. On webrtc-sctp 0.17.1 the sender emits FORWARD-TSN after the initial T3 interval of
about three seconds. In `association_internal.rs` the T3 branch resets the congestion window
to one MTU before the abandoned-chunk check. The public association configuration exposes no RTO
override. The viewer repairs application gaps independently. Recheck this test and the T3 branch
when upgrading the dependency.
