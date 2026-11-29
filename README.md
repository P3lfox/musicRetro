# Reproductor Retro

Lightweight native desktop music player with a 2000s console-menu aesthetic.
Built with Rust + Slint. No browser, no Electron, no webviews.

- **Targets:** Windows (primary), Linux; Android/iOS planned.
- **Spec:** see [`docs/SPEC.md`](docs/SPEC.md).

## Development

```sh
cargo run -p app-desktop            # debug
# Library: ↑/↓ PgUp/PgDn Home/End wheel, Enter → album stack
# Stack: ←/→ browse, Enter → CD out + PLAY?, Enter again → play, I info, Esc back
# Now Playing: Space pause, ←/→ track, Shift+←/→ seek 10 s, ↑/↓ volume, S shuffle,
#              R repeat (off/all/one), Esc back; N in Library reopens it
# Media keys / OS overlay: SMTC on Windows, MPRIS on Linux
cargo build --release -p app-desktop
cargo fmt --all && cargo clippy --all-targets -- -D warnings

# M1: command-line player (p pause, n/b next/prev, s <secs> seek, +/- volume, r repeat, i info, q quit)
cargo run --release -p retro-core --example play -- <file-or-folder>...

# M2: index folders (default: config.toml, else the OS music folder) and list albums
cargo run --release -p retro-core --example scan -- [folder]...
```

Linux builds need the D-Bus headers for media keys (`libdbus-1-dev` on Debian/Ubuntu,
`dbus` on Arch).

## Library folders

The app indexes the folders listed in `config.toml`; with none listed it uses
the OS music folder (`~/Music`, `%USERPROFILE%\Music`).

```toml
[library]
folders = ["/home/me/Music", "/mnt/nas/flac"]
```

| File | Linux | Windows |
|---|---|---|
| `config.toml` | `~/.config/reproductor-retro/` | `%APPDATA%\reproductor-retro\` |
| `library.sqlite` (index) | `~/.local/share/reproductor-retro/` | `%APPDATA%\reproductor-retro\` |
| cover thumbnails | `~/.cache/reproductor-retro/covers/` | `%LOCALAPPDATA%\reproductor-retro\covers\` |

Deleting the index or the thumbnail cache is safe; they are rebuilt on the next scan.

## Downloads

Windows builds are published on the GitHub **Releases** page.
