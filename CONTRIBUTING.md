# Contributing to Lowgi

Lowgi 2.x is a native Rust application for Windows x64. Start in [`rust/`](rust/) and follow the [build and test guide](rust/README.md). The original C# projects are available for reference. The Rust build still reads artwork from `LowgiUI/Resources`.

## Report a device problem

[Open an issue](https://github.com/BagerRyg/Lowgi/issues/new) with a short description of what you expected and what actually happened. Include the following details when available.

- The version and build from **Advanced → About Lowgi**, your Windows version, exact device model and connection type.
- Steps to reproduce the problem, including whether the device had just woken, reconnected or started charging.
- For a battery problem, include the displayed percentage, polling interval and what changed after **Devices → Rediscover Devices**.
- For an LED problem, include the mode, threshold, battery level, expected color, actual color and any other software controlling the lighting.
- For a performance problem, include the Task Manager metric, how long the app was running, the device count and whether the menu was open.

Use **Advanced → Open diagnostics folder** to find `errors.log` and `events.log`. For an intermittent failure, enable debug logging, reproduce it, then turn logging off. Share only relevant lines with UTC timestamps. Remove personal paths, device identifiers and other private information. Keep crash dumps private.

Successful tests on other Logitech models also help. Mention which battery, charging, reconnect and LED behaviors you verified.

## Change the Rust app

| Area | Source |
| --- | --- |
| Tray events, startup and warnings | [main.rs](rust/src/main.rs) |
| Themed menus, dialogs and icons | [menu.rs](rust/src/menu.rs), [paint.rs](rust/src/menu/paint.rs), [icons.rs](rust/src/icons.rs) |
| Device discovery and communication | [hid.rs](rust/src/hid.rs), [protocol.rs](rust/src/protocol.rs) |
| Polling, recovery and LED retries | [worker.rs](rust/src/worker.rs) |
| Settings migration and diagnostics | [settings.rs](rust/src/settings.rs), [diagnostics.rs](rust/src/diagnostics.rs) |

Keep patches focused. Run device I/O on the worker thread, let it sleep between events and avoid redundant LED writes. Keep new dialogs consistent with the selected theme. Preserve the upgrade path from older settings.

From the `rust` directory, run the following checks before opening a pull request.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
.\build.ps1
```

Include the reason for the change and the checks you ran. For UI changes, show both themes and mention the display scale. For protocol changes, add a regression test with a representative response and distinguish simulated results from physical device checks. For performance claims, compare the same machine, device, polling interval and measurement method.

Commit source, tests and intentional changes to `Cargo.lock`. Keep local builds, symbols, logs, settings and crash dumps out of pull requests.
