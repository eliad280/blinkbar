# BlinkBar

A tiny, fast application launcher for Windows, in the spirit of macOS Spotlight.
Press a global shortcut, type a few letters, press Enter - the app starts and the bar disappears.

Written in Rust directly on top of the Win32 API (no GUI framework, no runtime).
The release binary is under 500 KB and sits in the tray, so the bar opens instantly.

## Features

- Global shortcut (default `Alt+Space`) opens a single search bar - not a full window
- Finds Start Menu and Desktop shortcuts (`.lnk` / `.url`), Microsoft Store apps,
  and installed Steam and Epic Games titles, even without a shortcut
- Fuzzy matching, including initials (`vsc` finds Visual Studio Code)
- Your most used apps appear as tiles under the bar
- Settings window: change the shortcut, start with Windows, open on the primary
  monitor or the one where the mouse is
- Tray icon with Open / Settings / Refresh app list / Exit

## Usage

| Key | Action |
| --- | --- |
| shortcut | show / hide the bar |
| type | search |
| Up / Down (Left / Right on tiles) | move selection |
| Enter or click | launch and close |
| Esc or click elsewhere | close |
| Ctrl+Backspace | delete previous word |

Settings are opened from the tray icon (right click).

## Build

Requires Windows, [Rust](https://rustup.rs) and the MSVC C++ build tools.

```powershell
cargo build --release
```

The executable is `target\release\blinkbar.exe`.

## Data

Everything stays on your machine, under `%APPDATA%\blinkbar`:

- `config.txt` - shortcut and monitor option
- `usage.txt` - how many times you launched each app through BlinkBar

## License

MIT - see [LICENSE](LICENSE).
