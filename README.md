<div align="center">

# Lowgi

**Version 2.0.1 (Build: Dec. 2026)**

A lightweight Windows tray app for monitoring Logitech wireless batteries and controlling supported mouse LEDs.

[![Rust](https://img.shields.io/badge/Rust-2024-20252b?style=flat-square&logo=rust)](rust/)
[![Windows x64](https://img.shields.io/badge/Windows-x64-0969da?style=flat-square)](https://github.com/BagerRyg/Lowgi/releases/tag/v2.0.1)
[![GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-2da44e?style=flat-square)](LICENSE)

**[Download Lowgi.exe](https://github.com/BagerRyg/Lowgi/releases/download/v2.0.1/Lowgi.exe)** · [Release notes](https://github.com/BagerRyg/Lowgi/releases/tag/v2.0.1) · [Report a bug](https://github.com/BagerRyg/Lowgi/issues/new)

</div>

## What's new in 2.0.1

- Lowgi waits up to two seconds for a battery reply and retries on the existing connection before scanning again.
- The tray keeps the last known percentage visible during retries, even after a restart. Hover over the icon to see when the value is cached. Only fresh readings can change the LEDs or trigger low-battery warnings.
- Lowgi warns once per outage after at least two failed retries and **10 minutes or your update interval, whichever is longer**, measured from the first missed reading. A successful reading resets the timer.

## The Rust rewrite

Lowgi has been rewritten in **Rust** and optimized for a small memory footprint, responsive menus and reliable recovery when a device sleeps or disconnects. The app talks directly to Logitech HID++ devices through Windows HID. The tray, menus and dialogs use native Windows drawing APIs.

| | What changed |
| --- | --- |
| Distribution | One 629 KiB Windows x64 executable. No .NET runtime, separate HID service or G HUB connection required. |
| Idle resource use | The device worker sleeps between hardware events and scheduled checks. Lowgi releases its menu bitmap when the popup closes. |
| Responsiveness | Device I/O runs off the UI thread. Lowgi skips unchanged tray updates and avoids resending an LED color it already applied. |
| Recovery | Lowgi checks devices again after resume or a USB change, backs off when a device is asleep, and retries failed LED commands. |
| Diagnostics | Battery and lighting failures, recoveries and unexpected exits leave local reports. The tray links directly to the diagnostics folder. |

On one PC with a **PRO 2 LIGHTSPEED**, Windows Task Manager showed a steady **1.8 MB of RAM** for the Rust build while idle. This is a single observation. Memory use varies with Windows, connected devices and whether a menu is open.

## Install or upgrade

1. Download [Lowgi.exe for Windows x64](https://github.com/BagerRyg/Lowgi/releases/download/v2.0.1/Lowgi.exe) and place it in the folder where you want to keep it.
2. Quit any running copy from the tray. Click **Quit**, then **Confirm to Quit** within five seconds. The old and new builds share a single-instance lock.
3. Start `Lowgi.exe`. Open the tray menu and check **Devices**. Lowgi automatically selects a single detected device on a fresh setup.
4. To launch at sign-in, enable **Advanced → Autostart with Windows** in the new copy. Repeat this step if you move the executable. The startup entry is per user.

On first launch, Lowgi imports the most recent 1.x settings if it finds them and saves them in `%LOCALAPPDATA%\Lowgi\settings.json`. Existing Rust settings take precedence. The original C# configuration stays intact. The optional G HUB WebSocket backend and `appsettings.toml` overrides from 1.x are no longer used.

## Tray controls

<p>
  <img src="Assets/menu-dark.png" width="270" alt="Lowgi dark tray menu with numeric display, warnings, LED settings and theme controls">
  <img src="Assets/menu-light.png" width="644" alt="Light tray menu showing Advanced and the update interval choices">
</p>

- **Devices** lets you select which devices appear in the tray. Use **Rediscover Devices** to scan again and reapply lighting.
- **Display Numeric Icon** switches between the battery percentage and a device icon with a battery indicator. Hover over the icon for the device name and charge level.
- **Warn about low battery** uses a threshold of 2%, 5%, 10%, 15% or 20%. The default is 10%. Warnings pause while charging or full.
- **Advanced → Update interval** sets the polling interval to 1, 3, 5, 10, 15, 30 or 60 minutes. The default is 5 minutes.
- The **moon and sun** switch themes. In dark mode, Lowgi shows its own alerts above the taskbar for 12 seconds. Windows notification history does not retain these alerts.

### Mouse LED modes

| Mode | Behavior on supported devices |
| --- | --- |
| Dynamic (default) | Green when full, dim red at or below the threshold, dim white otherwise. |
| Bright White | White at full brightness. |
| Dim White | White at reduced brightness. |
| Low Battery | Red when the low-battery warning condition is met, dim white otherwise. |
| Always Off | Turns off supported LED zones. |

## Compatibility and troubleshooting

The Logitech **PRO 2 LIGHTSPEED** is the model tested with the Rust build. Other wireless Logitech devices may expose different battery or lighting features. A working battery reading does not guarantee LED support.

If a reading is missing, wake the device and choose **Devices → Rediscover Devices**. If the problem persists, open **Advanced → Open diagnostics folder** and check `errors.log` and `events.log`. Enable debug logging briefly to capture successful readings and LED acknowledgments.

<img src="Assets/alert-dark.png" width="390" alt="Example of a themed alert when an LED update fails">

See the [troubleshooting and build guide](rust/README.md) for log locations and crash reports. The [contribution guidelines](CONTRIBUTING.md) explain what to include in a device report and how to test changes.

## Source and license

The active project is in [`rust/`](rust/). Build it from the repository root with `.\rust\build.ps1`. The 1.x C# projects remain for reference. The Rust build reuses the original tray artwork.

Lowgi began as a fork of [andyvorld/LGSTrayBattery](https://github.com/andyvorld/LGSTrayBattery). Built for [RygTech](https://rygtech.org) and distributed under the [GNU GPL v3](LICENSE).
