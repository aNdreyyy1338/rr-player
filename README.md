<img src="assets/icon.png" width="96" alt="RR Player icon">

# RR Player

A lightweight, dark desktop player for [Radio Record](https://www.radiorecord.ru/) streams,
for Windows and Linux (X11 and Wayland).

- All stations with their original logos, kept up to date automatically via the Radio Record API
- "Now playing" for every station in the list, plus the cover art of the current track
- Search across stations, artists and titles; filter by genre or favorites
- Three stream qualities (AAC+ 32 / 64 / 96 kbps), automatic reconnect when the stream drops
- Tray icon (Windows): minimizing sends the player to the notification area, the tooltip shows the current track
- Remembers volume, favorites, the last station (resumes playback on start) and the window position

## Resource usage

Measured with a release build during playback:

| | Windows 11 | Linux (Ubuntu 26.04, KDE Plasma 6, Wayland) |
|---|---|---|
| RAM (private) | ~16 MB | ~24–29 MB |
| CPU (decoding + audio) | ~1–1.5 % of one core, idle or minimized | ~1 % of one core, window open |
| Executable | ~6.4 MB, no runtime or DLLs needed | ~9.4 MB |

On Linux, the resident size (RSS) was ~34–61 MB: it also counts shared libraries and the
window's shared-memory buffers, so it grows with the window size.

The UI does not use the GPU: on the test machine an empty OpenGL window alone took ~94 MB of
RAM, just for the graphics driver. Instead, a small CPU rasterizer (`src/render.rs`) draws into
a plain framebuffer (GDI on Windows, shared memory on X11/Wayland), and only when something has
actually changed.

## Building

Requires Rust (stable).

**Windows:** the MSVC build tools (for the bundled fdk-aac decoder).

```sh
cargo build --release
# -> target/release/rr-player.exe
```

**Linux:** a C/C++ compiler (for fdk-aac), pkg-config and the ALSA headers. On Debian/Ubuntu:

```sh
sudo apt install build-essential pkg-config libasound2-dev
cargo build --release
# -> target/release/rr-player
```

The X11 and Wayland libraries are loaded at runtime, so no extra development packages are
needed for them. The UI uses the system's sans-serif font as reported by fontconfig (with
Cyrillic support), falling back to Noto Sans or DejaVu Sans.

To install it for your user, with its icon and a launcher entry:

```sh
install -Dm755 target/release/rr-player ~/.local/bin/rr-player
install -Dm644 assets/icon.png ~/.local/share/icons/hicolor/256x256/apps/rr-player.png
install -Dm644 assets/rr-player.desktop ~/.local/share/applications/rr-player.desktop
```

Wayland ignores window icons: the desktop finds the icon through the app id `rr-player`,
which matches `rr-player.desktop`. Without that file the window shows a generic icon.
The entry starts `rr-player` from your `PATH`; if `~/.local/bin` is not on it, put the
full path into its `Exec=` line.

## Controls

| Key | Action |
|---|---|
| `Space` | Play / stop |
| `Ctrl+F` | Search |
| `Esc` | Clear search |
| Mouse wheel over the volume control | Change volume |
| Click on the star | Toggle favorite |

In the Windows notification area (icon orange = playing, grey = stopped):

| Mouse | Action |
|---|---|
| Left click | Show the window, or send it back to the tray |
| Middle click | Play / stop |
| Right click | Menu: show window, play/stop, quit |

On Windows, minimizing sends the window to the tray (no taskbar button); the close button quits
the player. On Linux there is no tray icon, and minimizing works as usual.

## Data

| What | Windows | Linux |
|---|---|---|
| Settings, cached station list | `%APPDATA%\rr-player\` | `$XDG_CONFIG_HOME/rr-player/` (usually `~/.config/rr-player/`) |
| Logo cache | `%LOCALAPPDATA%\rr-player\logos\` | `logos/` in the same folder |

The station list is reloaded on start and every 6 hours, "now playing" every 15 seconds
(paused while the window is minimized and nothing is playing). Changed logos are detected by
their URL and downloaded again; old cache files are removed.

## Architecture

| Module | Responsibility |
|---|---|
| `main.rs` | Window (winit), event loop, frame pacing, redraws only when something changed |
| `render.rs` | CPU rasterizer for egui meshes (anti-aliasing, textures, mipmaps) |
| `app.rs` | User interface (egui) |
| `audio.rs` | HTTP stream → ADTS/HE-AAC decoder (fdk-aac) → ring buffer → cpal (WASAPI on Windows, ALSA on Linux) |
| `api.rs` | Radio Record API, station list cache, background service |
| `images.rs` | Logo and cover loader with disk cache |
| `theme.rs` | Colors, fonts (Segoe UI on Windows, fontconfig on Linux), icons; the app icon comes from `assets/icon.png` |
| `tray.rs` | Tray icon and context menu (plain Win32, no extra crate; Windows only) |

## Tests

```sh
cargo test --release                            # renderer correctness
cargo test --release -- --ignored --nocapture   # live tests (network, audio) and benchmarks
```

## License

RR Player is released under the [MIT License](LICENSE). The license covers the code; the
Radio Record name and logo (`assets/icon.png`) belong to Radio Record and are not part of it.

HE-AAC is decoded with the Fraunhofer FDK AAC library (via the `fdk-aac` crate), which comes
with its own license. That is fine for personal use; check the FDK license before
redistributing builds.

RR Player is an unofficial client and is not affiliated with Radio Record.
