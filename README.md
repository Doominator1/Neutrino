# Neutrino

A remote desktop for a Windows PC with an NVIDIA GPU, with clients for macOS and Android. It puts latency ahead of picture quality.

> [!NOTE]
> This is a personal project at an early stage. Expect rough edges. Nobody independent has reviewed its security, so choose a strong password, or use it through a VPN.

## Features

- Encrypted, with a password the clients remember
- Hardware video encoding and decoding (HEVC)
- A virtual display at the client's own resolution and refresh rate
- Sound, with an option to mute the host's speakers
- Clipboard sync for text, images and files
- Microphone, camera and gamepad passthrough
- Trackpad and touchscreen controls on Android

## Requirements

| | |
|---|---|
| **Host** | Windows 11, an NVIDIA GPU with HEVC encoding, driver 531.61 or newer |
| **Mac** | Apple silicon, macOS 14 or newer |
| **Android** | Android 11 or newer, arm64 |

Optional, on the host:
- [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases), for gamepads
- Steam's Remote Play audio drivers, for the microphone

## Install

Download the app for each device from [Releases](../../releases/latest), or [build them](docs/BUILDING.md).

### Windows

Open `NeutrinoSetup.exe` and follow the steps. It isn't signed, so Windows may warn about it: choose **More info**, then **Run anyway**. To uninstall, use Windows' **Installed apps**.

Neutrino's icon is by the clock, maybe behind the ^ arrow.

Its menu has everything else:
- **Local IP** and **Public IP**, to enter on a client: local on the same network, public from anywhere else. They can change when the PC or its router reconnects or moves. Click one to copy it.
- **UPnP** asks the router to open the port by itself. **Fixed port** leaves that to you.
- **Change port…** (UDP 5160 by default)
- **Require password.** Without it, connections aren't encrypted, and only private and VPN addresses get in.
- **Password…** changes it
- **Start at startup**
- **Open log**
- **Uninstall…**
- **Exit**, which stops Neutrino until you open it again from the Start menu

Windows only accepts drivers from a signer it trusts, so installing adds the driver's certificate to the machine's trusted root authorities and publishers. The certificate is made for one build and its private key is deleted straight after. Uninstalling removes it.

To find the public address, the host asks Cloudflare's STUN server every few minutes.

### Mac

Unzip `Neutrino-macOS.zip` and move `Neutrino.app` to Applications. Apple hasn't checked it, so macOS blocks it the first time: open it once, then choose **Open Anyway** in System Settings > Privacy & Security.

It lives in the menu bar, and asks for Accessibility and Input Monitoring so it can send the mouse and keyboard to the host.

### Android

Open `Neutrino.apk` on the device to install it. Android may ask you to allow installing apps from your browser or file manager.

### Updates

Each app asks GitHub once a day whether there's a newer version. When there is, **Update to …** appears in its menu, and a click installs it.

## Use

Enter the host's address and connect: the public one from its tray menu, or on the same network its local one, like `192.168.1.20`. If the host uses another port, add it: `192.168.1.20:5000`. The first time, the client asks for the password, then keeps it in the Mac's keychain or the Android Keystore.

**On a Mac:** click the picture to capture the mouse and keyboard.

| Keys | |
|---|---|
| ⌃⌥⇧ | Release the mouse and keyboard |
| Esc, while released | Disconnect |
| ⌃⌘F | Full screen |
| ⌘O | Change the stats shown |

**On Android:** Back opens the menu. In **Touch controls**, choose how fingers work:
- **Trackpad:** a finger moves the pointer from where it is.
- **Touchscreen:** the pointer goes to where the finger is.

| Fingers | |
|---|---|
| Tap with one, two or three | Left, right or middle click |
| Hold, then move | Drag (two fingers: right button) |
| Move two | Scroll |
| Pinch | Zoom |
| Swipe three | Up: Task View. Down: desktop. Sideways: switch desktops |

With a mouse, click to capture it and press Ctrl+Alt+Shift to release it.

## Limits

- One client at a time; a new one replaces the last
- NVIDIA and HEVC only
- No relay: the client has to reach the host directly. That can't work from outside if the host's internet provider shares one address between customers (CGNAT).

## More

- [Building](docs/BUILDING.md)
- [How it works](docs/ARCHITECTURE.md)
- [Contributing](CONTRIBUTING.md)
- [Security](SECURITY.md)

## License

[MIT](LICENSE). `crates/host/nvenc/nvEncodeAPI.h` is NVIDIA's, also under MIT. Neutrino isn't affiliated with NVIDIA, Microsoft, Apple or Google.
