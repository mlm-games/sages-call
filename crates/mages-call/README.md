# mages-call

Mages' native call component: a Mages-owned MatrixRTC call, its state, its media
routing, and the host shims that keep it alive.

Four crates, and the boundaries are the design:

```text
mages-call/                  state, frames, capture, the call actor
  src/state.rs               Mages' own tile model: TileId, TileKind, CallState
  src/frame.rs               FrameSlot, VideoFrame, rotation, validation
  src/capture.rs             capture ingress, audio egress, the mixer
  src/media.rs               the ONLY file that knows matrix_rtc_media
  src/backend.rs             the internal trait over a media engine
  src/actor.rs               one owned call, one thread, one LocalSet
  src/matrixrtc.rs           the MSC4195 LiveKit transport (feature `matrixrtc`)
  src/fake.rs                colour bars and a local roster (feature `fake`)
  src/errors.rs              CallError, and the classifier that makes it nameable

mages-call-repose/           the call screen as Repose views
  src/video_tile.rs          the I420 tile: a repose_render_wgpu::Callback
  src/shaders/*.wgsl         I420 -> RGB, limited-range BT.709
  src/screen.rs              ranked grid, spotlight, controls, diagnostics

mages-call-ffi/              the UniFFI surface, as a shape to fold into Mages
examples/call-lab/           milestone 0: the whole screen, no server
```

## What is verified here, and what is not

Verified by running it:

- `cargo test --features fake` — 86 tests over the tile model, the frame handoff,
  the constraint mapping, the audio mixer, the error classifier and the actor's
  publication lifecycle (plus 9 renderer tests in `mages-call-repose`).
- `cargo check --features matrixrtc` — the LiveKit adapter, against the real
  `matrix-rust-rtc` v0.4.0-rc.1 source, libwebrtc and all.
- `cargo run -p call-lab` — the screen opens, the roster ranks, the pumps start.

Not verified here, and each needs a real homeserver:

- Two Mages sessions joining a live MatrixRTC call and exchanging media keys.
- The interop check against another client, which is protocol interop rather than
  Element parity: the goal is that Mages is not islanded.
- Anything on Android: capture, playback, the foreground service, and whether the
  Repose surface hosts inside Mages' Compose `Activity`.

## The two things that will break first

**1. `matrix-sdk` must resolve to the same source as `matrix-rust-rtc`'s.**
`Call::join` takes a `matrix_sdk::Room`, and Rust has no notion of two
compatible-but-distinct copies of a crate. `matrix-rust-rtc` pins
`matrix-org/matrix-rust-sdk` at `c6ad52ecc09eaa36601f55effb0a48a533eb87dd`
(0.19.1, edition 2024, `rust-version = 1.96`); Mages was on crates.io `0.19.0`,
which carries neither. **Mages' `rust/Cargo.toml` has moved to that git rev**,
with `rust-version` from `1.85` to `1.96`. Mages' checked-in toolchain is already
1.98.0, so no toolchain download was needed.

Mages' `Cargo.toml` also carries a commented-out `[patch.crates-io]` block pointing
at the mlm-games fork. Those lines must stay commented: pointing a dependency's
source at a fork while the engine pins upstream is how you get two `matrix-sdk`
copies and a `Room` the engine will not accept. Nothing in Mages currently uses a
fork-only API, so removing the possibility costs nothing.

The three patches `matrix-rust-sdk` carries in its own `[patch]` table
(`async-compat`, `const_panic`, `zxcvbn`) must be replicated in the **consuming**
workspace's root, because Cargo does not propagate a dependency's `[patch]`. This
workspace already does; see its `Cargo.toml`. Cargo prints
`warning: patch … was not used in the crate graph` for any patch nothing in the
current graph depends on — informational, not a build failure.

The same migration is what turns membership on, and this is not obvious from
either manifest. The membership bridge reads `room.sticky_events()`, which is fed
only by sliding sync's `sticky_events` extension, and `matrix-sdk-ui`'s
`room_list_service` requests that extension behind **`matrix-sdk-ui`'s own
`unstable-msc4354` feature** — which crates.io `0.19.0` does not even have.
`matrix-rtc-livekit`'s `matrix-sdk` feature enables it on the git rev
(`matrix-sdk` → `matrix-sdk-ui`/`unstable-msc4354`), but features do not unify
across two copies of a crate, so Mages' `SyncService` built on crates.io gets no
extension and the roster stays empty while our own membership publishes
correctly. After the rev swap it arrives for free; there is no separate line to
add.

**2. The `matrixrtc` feature pulls libwebrtc, so it cannot be the default.** It
brings in `livekit` → `webrtc-sys` → a native C++ build, ~8–15 MB per ABI, and a
toolchain requirement. Keep it off for CI jobs without a C++ compiler. Mages
should gate it on the native targets and keep the web build on its existing call
path — the LiveKit crate is not a WASM media engine.

## What a deployment has to provide

Four homeserver-side gates, in the order they fail:

1. **MSC4354 sticky events.** Membership is a sticky event, with no state-event
   fallback unless the Element Call compat mode is chosen — and that mode also
   stops the media keys reaching spec-current peers. A homeserver without
   sticky support cannot host a call.
2. **MSC4143 transport discovery.** `GET /rtc/transports` is tried first. Synapse
   answers `200 {}` when `matrix_rtc.transports` is unset, which reads as "no
   transport", so the engine needs a fallback. `.well-known`'s
   `org.matrix.msc4143.rtc_foci` is read for one when the host does not name a
   URL (`matrixrtc.rs`); `matrix-rust-rtc` itself does not look there.
   `StartRequest::livekit_service_url_fallback` beats both.
3. **Power level for `m.rtc.slot`**, default the room creator. Anyone else
   pressing "start call" gets `M_FORBIDDEN`, which the classifier reports as
   `Signalling`.
4. **MSC4140 delayed events** are wanted but not required: without them the dead
   man's switch degrades to membership-lifetime alone and a crash lingers for
   `sticky_duration_ms` (an hour).

## What Kotlin decides about a join

Passed as one `FfiCallConfig` record, because these are per-join rather than
per-install: the same install interoperates with Element Call in one room and
with a spec-current peer in another.

| Field | Default | What it costs |
|---|---|---|
| `slot_id` | `m.call#ROOM` | — |
| `livekit_service_url_fallback` | `None` → `.well-known` → transport endpoint | — |
| `element_call_compat` | `Off` (spec-current only) | `StateEvents` matches Element Call's own `compatibility` default, `StickyEvents` its `matrix_2_0` mode; either makes Element Call see the call, and both send media keys as `io.element.call.encryption_keys` *instead of* `m.rtc.encryption_key` |
| `require_cross_signed_sender` | `true` (MSC4153) | `true` discards a key from a device that is not cross-signed: the roster and tiles render and the audio is silently undecryptable |

The last one is the trap. It is an engine default with a real consequence — a
deployment that never set up cross-signing hears nothing and has no error to
point at — so it is an explicit field rather than a buried option.

## How the call is shaped, and why

Two upstream constraints decide the actor's whole design:

- `Call::join` **must** run inside a `tokio::task::LocalSet` — it panics outside
  one, because the core's command sender is `?Send`.
- `Call::leave` **consumes** the `Call`.

Neither composes with an `Arc<Call>` behind a `watch` channel. So the call lives on
a dedicated OS thread driving a `LocalSet` over **Mages' existing runtime** — a
second reactor would give the SDK two independent timer contexts — and everything
else talks to it through channels.

The actor owns the backend (so `leave` runs exactly once and sends the Matrix
leave; a dropped `Call` never does, and peers keep a ghost membership until the
sticky event's lifetime expires), the per-stream frame pumps, the local publish
handles, and every write to the state channel.

The loop polls rather than `select!`s. A `select!` over `&mut self` fields is
rejected by the borrow checker, and the workarounds all cost more than they buy.
Polling is also the right shape: commands need prompt handling, but media does not
flow through the loop at all — the pumps write into `FrameSlot`s and the mixer
directly — so there is no per-frame wakeup to serve.

## Rules the code holds to

These are the ones that are invisible until they are not:

- **A tile is `(member_id, kind)`, never a user ID.** `member_id` is the per-join
  membership, so one user on two devices is two tiles, and one membership can
  publish a camera and a screen share at once. Keying by user ID merges two live
  streams.
- **Our own tile is beside the ranked list, never in it.** The engine puts it
  there deliberately, and we do not subscribe to our own media.
- **The rank order is the engine's.** It is damped — hero, raised hand, speaking,
  has-video, join time — and re-sorting by speaking here undoes the damping.
  Never put it in a `BTreeMap` keyed by member.
- **Pumps are keyed by `(member_id, stream kind)`, not by tile.** An audio-only
  participant has a tile with no video, and iterating tiles leaves them silent.
- **Camera and microphone are muted, not retracted.** Peers must be able to tell a
  deliberate off from a wedged sender. **A screen share is retracted**, because a
  share has no "off" state and a muted one leaves peers rendering an empty tile.
- **A publication is muted until the host has pushed a frame.** Publishing
  unmuted and muting after opens a hot-mic and hot-camera window.
- **Staleness is measured on our own clock.** The engine's `timestamp_us` is the
  transport's; subtracting it from a local `Instant` is meaningless.
- **Chroma dimensions round up.** `height / 2` truncates and shifts every
  odd-sized stream by a row, which shows as chroma skew.
- **Rotation is applied by the renderer.** A 90-degree frame is stored portrait,
  and a shader that ignores it shows side-lying video.
- **`visible: false` pauses a stream, it does not disable it.** Disabling is what
  silences the call; pausing is what saves the battery.
- **Nothing the actor holds may block on a lock.** The actor thread runs inside
  `Runtime::block_on`, where `tokio`'s `blocking_lock` *panics*, and the
  `CallBackend` accessors are synchronous so they cannot await one either. The
  `Call` therefore sits in a `RefCell` on that thread — which is safe precisely
  because a backend never leaves it.

## The renderer

Repose's documented seam for this is `repose_render_wgpu::Callback` — a
`WgpuCallback` payload placed by `repose_canvas::Embedded`. So this adds no view
type to Repose and forks no renderer.

- Upload only when the frame's generation moved. Re-uploading 640×360 of YUV 30
  times a second for a static tile is the largest waste available in a call UI.
- Convert on the GPU. Never YUV-to-RGB on the CPU.
- Report the tile's painted rect from `paint`, which has both the layout result
  and the DPI scale. `on_size_changed` reports dp, and the engine wants physical
  pixels.
- Fit cameras, cover shares: a camera cropped to a square loses the top of
  somebody's head; a share letterboxed into a tile is unreadable.
- The colour transform is **limited-range BT.709**, stated explicitly in the
  shader because it is a choice, not a fact — the range and matrix of a MatrixRTC
  stream come from the sender's capture path and are not negotiated.

## Running it

```sh
cargo test --features fake          # 86 tests, no C++ toolchain, no server
cargo check --features matrixrtc    # the LiveKit adapter, needs clang++
cargo run -p call-lab               # the screen, with fake participants
```

`call-lab` is milestone 0 and its job is to make the renderer questions
answerable without a homeserver: is the I420 upload right, does the generation
skip skip, is the aspect fit right, does the rank order survive, does a tile
report its painted size, does an audio-only participant still get a tile.

## Diagnostics

The panel this crate can populate is where MatrixRTC actually fails, and the
kinds are deliberately more specific than an error string:

| Kind | Means |
|---|---|
| `TransportUnavailable` | the homeserver advertises no MatrixRTC transport |
| `AuthServiceUnreachable` | the authorisation service refused or was unreachable |
| `SfuUnreachable` | the SFU connection failed or dropped |
| `Signalling` | membership or slot state failed — often a power level |
| `Encryption` | frames arrive and cannot be decrypted |
| `NoMedia` | joined, roster correct, no pixels — the common one |
| `PermissionDenied`, `MediaDevice`, `NetworkLost` | the host's own failures |

`NoMedia` is detected from `FrameSlot::last_frame_age`, and it is worth having: a
UI without it shows black rectangles forever and the user blames the network.

## FFI

`mages-call-ffi` is a **reference shape, not a crate to ship alongside Mages**.
Mages already has one FFI crate, one `Client` object and one runtime; a second
runtime is exactly the class of bug that shows up as a call that joins and then
goes silent.

So it demonstrates the shape instead: a factory installed once at startup, so
Mages owns the `Client`, the `SyncService` and the room lookup, and Kotlin can
never hand Rust an SDK room. `FfiCall::new(room_id, intent, config)` takes a
`FfiCallConfig` and the factory passes it straight through as a `StartRequest`,
so the decisions about what goes on the wire are made by the caller and not
re-derived later. Deliberately absent, because they belong to Kotlin: permissions,
the foreground service, audio routing, PiP, ringing. No video crosses FFI — that
goes to the GPU. What crosses is state.

## Licensing

Mages is AGPL-3.0. `matrix-rust-rtc` is AGPL-or-commercial and its crates are
`publish = false`, so it must be a git dependency and never a crates.io one;
contributions upstream carry the Element CLA. Repose is MPL-2.0, which links
against AGPL fine. Review the distribution plan before shipping, and do not lift
Element's UI code.

## Milestones

0. **`call-lab`.** Done, above: the whole screen with fake participants.
1. **Receive-only MatrixRTC.** Remote tiles render *and are audible*. Both, not
   one: remote PCM crosses the transport by value and somebody has to write it to
   a speaker. Audio without video is the case that is easy to declare done and is
   not.
2. **Microphone.** Android `AudioRecord` → PCM → the publish handle.
3. **Camera.** CameraX `YUV_420_888` → I420 → publish, plus a local preview off the
   same slot path.
4. **Behind a feature flag.** Mages' existing call path stays the default and
   remains the fallback; a failed native join falls back with diagnostics.
5. **Desktop screen share.** PipeWire portal first if desktop is the priority.

Interop is tested against another client for protocol reasons, not parity: the
point is that Mages is not islanded.
