# Slisic

Slisic is a local-first desktop music library and player. It combines URL
downloads, local folder import, predictive-topology playback, waveform editing,
managed media tooling, and read-only remote listening in one Tauri application.

The app is built for a library that lives on disk. The database stores the
relationships between collections, groups, tracks, playlists, exclusions, and
edited ranges; the audio files remain in the configured save root. Remote Share
publishes the active listening session without turning the relay into an audio
host or granting viewers library write access.

## Core Behavior

### Library And Storage

- The default save root is the user's documents folder under `slisic`.
- Collections own downloaded or imported music files.
- Groups belong to collections and give playlist configuration a smaller scope
  than a whole collection.
- Playlists are made from collections, groups, and extra tracks.
- Excludes and liked state are stored as library facts, not as playback-only
  UI state.
- Local collection manifests use `.slisic.collection.toml` so imported folders
  can restore collection, group, music, range, and liked evidence.

### Download And Import

- URL ingestion is powered by `yt-dlp`.
- Download tasks persist residual leaf work so interrupted playlist downloads
  can resume without re-probing completed work.
- Provider access failures such as private videos are terminal leaf failures;
  they are not retried.
- Downloaded files are committed through the collection importer before they
  become stable library music.
- Local folder import scans recursively and accepts files that FFmpeg can decode.
- Existing files and temporary residue are recovery evidence only; they do not
  define playlist membership.

### Playlist Playback

- The playable-source index prepares a model-selected first slot for each
  playlist so startup does not need to scan the full library.
- Initial selection is centerless: it samples trained topology without inventing
  a previous-track anchor or persisting a fixed random order.
- Later tracks are selected by the predictive audio-style path from the current
  track, recent history, and the playlist-scoped candidate field.
- The player consumes an explicit queue and does not query playlist membership.
- Queue refreshes are generation checked, so late async results cannot replace a
  newer playback session.
- Backend playback normalization currently targets `-18 LUFS`.

### Recommendation Model

- FFmpeg-decoded PCM becomes a typed perceptual fingerprint. Training induces
  neighborhoods, basins, manifold residence, and reachable transitions rather
  than treating the library as a fixed list of music embeddings.
- Anchor, candidate, and history projections compose local continuity with an
  inverted-U transition drive, programmatic coverage, recovery, and distribution
  rebalancing.
- Exact recent-history exclusion and continuous basin fatigue prevent weak local
  attractors without imposing a mechanical maximum run length.
- Source-basin composition corrects sampling area so large collections do not
  dominate only because they contain more tracks.
- Cached model artifacts are keyed by audio identity, edit range, model version,
  and file metadata. Cache availability changes latency, never library
  membership or playability.

### Remote Listening

- Slisic can expose a Host through one user-visible connection code. The Host
  identity is a persistent device key; knowing the code grants a viewer session,
  not ownership of that code.
- The browser viewer can select and stop playback but cannot edit the Host
  library, playlists, liked state, ranges, or connection-code ownership.
- The relay handles connection codes, presence, RPC and WebRTC signaling.
  Audio travels over one unordered, zero-retransmission DataChannel.
  ICE prefers a direct path and can use an authenticated TURN server if needed.
- The Host clips the local source, applies its loudness gain and emits AAC-LC
  fragments as soon as they are encoded. The viewer requests 64, 96, 128 or
  192 kbps based on playable buffer and delivery rate.
- The audio element owns elapsed time and track boundaries. A signaling
  reconnect preserves the current media timeline and the in-memory buffer.

### Spectrum And Editing

- The spectrum page renders waveform summaries and tiles for the current track.
- Zoom, pan, selection editing, playhead presentation, and seek are separate
  behavior owners.
- Track identity is projected from a normalized file path before it keys waveform
  cache or playback scope.
- Selection edits operate in real audio seconds; visual padding is never an
  editable audio range.
- Edited titles and ranges update library music identity and the active playback
  session when the edited track is current.

### Desktop Runtime

- The frontend is React 19 on Rsbuild.
- The shell is Tauri 2 with Rust backend commands exported to TypeScript through
  Tauri Specta.
- SurrealDB through `appdb` stores the local application data.
- FFmpeg and yt-dlp are managed binaries. The app installs or updates them in
  the background and defers activation while playback or download work is active.
- A bundled Bun runtime sidecar is included for packaged desktop builds.

## Repository Layout

```text
src/
  App.tsx                         Main page composition
  cmd/                            Generated Tauri command bindings
  components/                     Playlist, config, playback, and spectrum UI
  flow/                           Frontend state machines and effect owners

src-tauri/
  src/app.rs                      Tauri command/event registration
  src/domain/downloads/           URL download task lifecycle
  src/domain/collection_import.rs Collection import and manifest ownership
  src/domain/playlists/           Library and playlist persistence
  src/domain/playlist_playback/   Playable index and recommendation planning
  src/domain/player/              Playback lifecycle, waveform, and seek
  src/domain/remote_share.rs      Host session and local API
  src/domain/remote_share/        Queue, first slot, ownership and signaling
  src/domain/remote_media.rs      Incremental fMP4 and fragment cache
  src/domain/media_wire.rs        SLH2 framing and systematic parity
  src/domain/media_writer.rs      Deadline scheduling and channel backpressure
  src/domain/remote_p2p_transport.rs WebRTC negotiation and trickled candidates
  src/domain/remote_host_identity.rs Device identity and code ownership
  src/domain/meta/                Save root configuration
  src/utils/                      Window, binary, file, and platform utilities

docs/
  blog/                           Design notes and model explanations
```

## Toolchain

- Bun is the JavaScript package manager and script runner.
- Rust is required for the Tauri backend. The crate declares Rust `1.95.0`.
- Tauri CLI is installed as a dev dependency.
- FFmpeg and yt-dlp are runtime-managed by the app; they do not need to be
  installed globally for normal app use.

Install dependencies:

```bash
bun install
```

Run the desktop app in development:

```bash
bunx tauri dev
```

Run the frontend only:

```bash
bun run dev
```

Build the bundled Bun sidecar:

```bash
bun run sidecar:build
```

## Verification

Frontend checks:

```bash
bun run fmt:check
bun run lint
bun run typecheck
```

Rust check:

```bash
bun run rust:check
```

Rust tests:

```bash
cargo test --manifest-path src-tauri/Cargo.toml
```

Focused playback queue tests:

```bash
cargo test --manifest-path src-tauri/Cargo.toml queue -- --nocapture
```

Full project check:

```bash
bun run check:all
```

`check:all` runs the frontend build, so use the narrower checks when a change
does not need packaging or bundle validation.

## Design Notes

The behavior design documents are part of the project contract:

- `docs/project-behavior.design.md`
- `src-tauri/src/domain/downloads/download-behavior.design.md`
- `src-tauri/src/domain/playlist_playback/playback-selection.design.md`
- `src/components/spectrum/SpectrumVisualizer.design.md`
- `docs/blog/playlist-local-attractors.md`
- `docs/remote-share-webrtc-architecture.md`
- `docs/remote-connection-code-ownership-architecture.md`

They describe the owner boundaries, invariants, fallback rules, cache rules,
async cancellation rules, and known exceptions for the main behavior systems.
