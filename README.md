<div align="center">

<img src="assets/demo.gif" alt="" width="680" />

# Xbox Quick Off

**Power off your Bluetooth Xbox Wireless Controller on Windows in seconds.**

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D6?style=flat-square&logo=windows11&logoColor=white" alt="" height="30" />
  <img src="https://img.shields.io/badge/Built%20with-Rust-CE422B?style=flat-square&logo=rust&logoColor=white" alt="" height="30" />
  <img src="https://img.shields.io/badge/Memory-~3.4%20MB%20RAM-16A34A?style=flat-square" alt="" height="30" />
  <img src="https://img.shields.io/badge/Binary-~500%20KB-242428?style=flat-square" alt="" height="30" />
</p>

</div>

<br />

## Why Xbox Quick Off?

Turning off an Xbox controller over Bluetooth on Windows normally means holding the Guide button for 6 to 10 seconds until the light fades. **Xbox Quick Off** runs quietly in your system tray and lets you shut it down in seconds with your own shortcut.

## Features

- **Custom Hold Duration:** Hold the Guide button for `1s` to `10s` (default `3s`) to turn off your controller.
- **Double-tap Mode:** Quickly press the Guide button twice to power off.
- **Custom Button Combo:** Record any combination of buttons or triggers directly from your controller (default `View + Menu`) with a custom hold timer.
- **Taskbar Icon & Live Battery:** Shows a clean gamepad icon with live remaining battery level on your taskbar while your controller is connected. Optionally enable one-click power-off or hide it from the right-click menu.
- **Conflict-Free Toggles:** One-click switches to disable Windows Game Bar and Steam Big Picture / Guide chords so they never pop up while turning off your controller.
- **Vibration Feedback:** Subtle rumble confirmation when your shortcut triggers.
- **Zero-Setup Portable App:** Automatically adds itself to Windows Search and offers a built-in **Start with Windows** toggle (no UAC prompt at logon).

## Ultra-Lightweight Footprint

Built natively in Rust with direct Windows APIs (no Electron, no Chromium, no .NET runtime):

| Metric | Usage |
| :--- | :--- |
| **Private RAM** | **~3.4 MB** |
| **Idle CPU** | **~0%** |
| **Executable Size** | **~500 KB** (single `.exe`) |

## Quick Start

1. Download **`XboxQuickOff.exe`** from the [Releases](../../releases) page and place it in any folder you like.
2. Double-click **`XboxQuickOff.exe`** (accept the one-time Administrator prompt).
3. The settings window opens automatically, and **Xbox Quick Off** is added to Windows Search. Turn on **Start with Windows** inside settings if you want it to run silently on every boot.

### Build from source (optional)

Requires [Rust](https://rustup.rs/) on Windows:

```powershell
cargo build --release
```

The standalone binary will be created at `target\release\XboxQuickOff.exe`.

> **Note:** Powering off works by resetting the Bluetooth adapter hosting your controller, which mimics a PC shutdown so the controller turns off immediately instead of blinking. Other devices connected to the same Bluetooth adapter may briefly disconnect and reconnect. Devices using their own 2.4 GHz USB dongle are unaffected.

## Credits & License

- Source code is licensed under the [MIT License](LICENSE).
- [Xbox Controller](https://icons8.com/icon/sY9Y61aHdgZv/xbox-controller) icon by [Icons8](https://icons8.com) (used under the Icons8 free license).
- Independent open-source utility. Not affiliated with or endorsed by Microsoft or Xbox.
