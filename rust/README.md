# Lowgi for Windows x64

**Version 2.0.1 (Build: Dec. 2026)** · [Published releases](https://github.com/BagerRyg/Lowgi/releases) · [Tray controls](../README.md#tray-controls) · [Contribution guidelines](../CONTRIBUTING.md)

## Moving from 1.x

Quit the previous copy before starting `Lowgi.exe`. The two versions share a single-instance lock to prevent competing LED commands. If Lowgi says it is already running, close the notice, then choose **Quit** and **Confirm to Quit** from the old tray icon.

The first Rust launch reads the most recently modified `%LOCALAPPDATA%\RygTech\Lowgi_Path_*\*\user.config` when no Rust settings exist. It imports selected devices, icon style, theme, low-battery preferences, update interval, LED mode and debug logging. Subsequent launches use `%LOCALAPPDATA%\Lowgi\settings.json`.

Choose a permanent location for the executable before enabling **Advanced → Autostart with Windows**. Lowgi registers the current executable as `LowgiGUI` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. If you switch versions or move the file, enable autostart again in the copy you intend to run.

## Performance and recovery

Lowgi uses one process. A worker owns the HID handles and waits for input, a settings change or the next deadline. The tray handles Windows messages independently. The build precomputes icon layers, and the menu releases its drawing surface when hidden. The release profile uses link-time optimization and the static MSVC runtime.

Lowgi communicates directly with compatible Logitech HID++ devices. It handles battery features `0x1000`, `0x1001` and `0x1004`, and lighting features `0x8070` and `0x8071`. The 1.x G HUB WebSocket backend and `appsettings.toml` overrides are outside the Rust build.

- **Battery readings** allow up to two seconds for a reply. Lowgi logs the first miss and retries on the existing connection after 1, 3, 6 and 10 seconds before falling back to discovery. USB changes and resume also trigger a scan. The tray keeps the last percentage for each selected device across restarts. Hover to check if a value is cached. Cached values never drive lighting or low-battery warnings.
- **Unavailable readings** trigger one notice per outage only after a fresh failed check, at least two retries and at least 10 minutes since the first miss. Longer update intervals raise that minimum to the selected interval. A valid reading resets the warning. Update intervals include 1, 3, 5, 10, 15, 30 and 60 minutes.
- **LED commands** are sent when the requested state changes or a device needs resynchronization. Lowgi can retry a failed write up to three times. On readable `0x8070` zones, it checks the effect and color. An acknowledgment alone cannot confirm the physical light changed.
- **Alerts** use Lowgi's own 12-second popup in dark mode and Windows notifications in light mode. Dark alerts do not enter Windows notification history. Startup notices and errors use the app theme.

## Diagnostics

Open **Advanced → Open diagnostics folder** or navigate to `%LOCALAPPDATA%\Lowgi\diagnostics`. Reports stay local. The three logs use UTC and each rotates at 1 MiB with one previous copy.

| File | What to check |
| --- | --- |
| `errors.log` | Read failures, missed devices, LED command attempts and device responses when available. |
| `events.log` | Startup, shutdown, recovery and unexpected exits. |
| `debug.log` | Successful readings and command acknowledgments while debug logging is enabled. |
| `heartbeat.txt` | Updated once a minute and removed on clean exit. A leftover marker prompts a warning at the next launch. |
| `lowgi-*.txt`, `lowgi-*.dmp` | Rust panic reports include a source location and backtrace. Native exceptions trigger a report and a best-effort minidump. |

For a missing reading, wake the device and choose **Devices → Rediscover Devices**. This also reapplies lighting. For a persistent issue, follow the [device reporting guide](../CONTRIBUTING.md#report-a-device-problem). Crash dumps can contain private information.

## Build and test

For development, install stable Rust with Cargo for `x86_64-pc-windows-msvc`, Visual Studio Build Tools with **Desktop development with C++**, a Windows SDK and PowerShell 7. Use a full checkout so the build can find the original artwork in `../LowgiUI/Resources`.

From the repository root, run the following in PowerShell.

```powershell
Set-Location rust
.\build.ps1
```

The script uses a project-local toolchain when present and otherwise uses Cargo on PATH. It runs the locked release tests, including isolated crash checks, and builds `target/release/Lowgi.exe`. Keep the matching `Lowgi.pdb` privately for crash analysis. The executable runs on its own.

The default tests render both themes offscreen. With Cargo on PATH, run the optional live checks from the same directory on a Windows desktop with Explorer and a connected Logitech receiver.

```powershell
cargo test --release --locked -- --ignored --test-threads=1 --nocapture
```

These checks exercise duplicate launch, read battery data and briefly display the tray in the saved theme. They leave settings and device lighting unchanged. Actual LED color changes need a separate physical check.
