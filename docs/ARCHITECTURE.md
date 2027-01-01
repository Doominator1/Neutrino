# How Neutrino works

The host captures its screen, encodes it on the GPU and sends it over UDP. The client decodes and shows it, and sends input back.

## Layout

| Path | |
|---|---|
| `crates/proto` | Wire protocol, transport, congestion control, clock sync |
| `crates/host` | Windows host: capture, encoding, input, audio, service and tray |
| `crates/camera` | The virtual camera apps on the host see |
| `crates/setup` | The Windows installer |
| `crates/client-core` | Client networking and audio, with a C interface |
| `crates/client-android` | Android's native half: decoding, audio and JNI |
| `apps/macos` | Mac app (Swift) |
| `apps/android` | Android app (Java) |
| `driver` | NeutrinoVDD, the virtual display driver (C++) |
| `tools/loopback` | Streams fake frames through a simulated bad network |
| `tools/icon` | Draws the icons |

## Host

`neutrino.exe` has three roles:
- **Service:** starts the other two and restarts them if they stop.
- **Engine:** does the streaming. It runs as SYSTEM in the signed-in user's session, so it can show and control the lock screen, UAC prompts and elevated windows.
- **Tray:** the icon and its menu, running as the user.

`NeutrinoSetup.exe` carries it, the camera and the display driver, and installs them to Program Files.

A frame goes through these steps:
1. NeutrinoVDD adds a display with the client's resolution and refresh rate. The host's own screens turn off or mirror it.
2. Desktop Duplication delivers each new image as a GPU texture.
3. The pointer is drawn into it, unless the client draws its own.
4. NVENC encodes it as HEVC, without B-frames.
5. The transport sends it.

`internet.rs` finds the host's public address and, with UPnP on, keeps its port open on the router.

Input is injected with `SendInput`. The host releases every held key and button when a session ends.

## Client

The Rust core receives frames and keeps the clocks in sync. The Mac app decodes with VideoToolbox and presents with Metal. The Android app decodes with MediaCodec straight to the screen.

## Protocol

Everything uses one UDP socket, with datagrams of at most 1200 bytes. A few types set up and keep the session:

| Type | Purpose |
|---|---|
| `LOGIN` | The password login |
| `SEALED` | Any of the others, encrypted |
| `HELLO` | The client asks for a stream, or changes the current one |
| `SETUP` | The host is there and getting ready |
| `WELCOME` | The stream is ready, with the settings in use |
| `REJECT` | Why there's no stream: the password, or the settings |
| `PING`, `PONG` | Clock sync and round-trip time |
| `BYE` | The session is over, and why |
| `LINK` | The transport below |

With a password, the client first logs in with OPAQUE (`proto::login`). That gives both sides the same new key, and every packet after it is sealed with AES-256-GCM (`proto::channel`). `proto::door` is the host's side: who gets in, and how often they may try.

The transport (`proto::link`) carries reliable, ordered messages on separate channels, so sound never waits for video. Lost packets are sent again. Small input messages and the last packet of each frame are sent twice, since nothing after them would quickly reveal a loss.

Congestion control (`proto::rate`) raises the bitrate while packets arrive on time and cuts it when they're late. When the link falls behind, new images are skipped instead of queued.

## The latency number

The number in the corner covers the way from an input on the client to its result on the client's screen: the trip to the host, the wait for the next image, capture, encoding, the trip back, decoding and display. It can't see delays in the mouse, the keyboard or the screen itself.
