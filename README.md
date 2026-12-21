<p align="center">
  <img src="docs/images/header.png" alt="SteamShelve">
</p>

<p align="center">
  <a href="https://github.com/Elle40-gh/SteamShelve/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/Elle40-gh/SteamShelve?sort=semver"></a>
  <a href="https://github.com/Elle40-gh/SteamShelve/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/Elle40-gh/SteamShelve/ci.yml?branch=main&label=CI"></a>
  <img alt="Linux, SteamOS and Windows" src="https://img.shields.io/badge/platform-Linux%20%7C%20SteamOS%20%7C%20Windows-informational">
</p>

SteamShelve adds the games you installed yourself to Steam as non-Steam shortcuts, with
art from [SteamGridDB](https://www.steamgriddb.com/). It can also sync their saves
between your devices. It runs on Linux, SteamOS and Windows.

![Shortcuts in the grid view](docs/images/shortcuts-grid.png)

## Features

- **Import:** scan folders or pick executables. Games already in Steam and games Steam
  installed are skipped.
- **Art:** portrait, wide, hero, logo and icon from SteamGridDB. Pick other images for
  each slot.
- **Shortcut manager:** rename shortcuts, relink broken ones, remove duplicates, fetch
  missing art and restore backups.
- **Launch presets:** turn gamemode, MangoHud or your own options on per game.
- **Save sync:** keep saves the same on every device through Google Drive, Dropbox,
  OneDrive or a synced folder.
- **Handhelds:** a touch layout, and SteamShelve can add itself to Steam for Game Mode.
- **Command line:** import, scan, list and sync from a terminal.

![Shortcuts in the list view](docs/images/shortcuts-list.png)

## Install

Download a file from the [latest release](https://github.com/Elle40-gh/SteamShelve/releases/latest).

| System | File | Notes |
| --- | --- | --- |
| Windows | `steamshelve-<version>-windows-x86_64-setup.exe` | Installs for the current user with a Start menu entry. The `.zip` is for portable use. |
| Linux, SteamOS | `steamshelve-<version>-x86_64.AppImage` | Make it executable and open it. **Install for this user** adds it to the application menu. |
| Linux | `steamshelve-<version>-linux-x86_64.tar.gz` | The same program plus `steamshelve-cli`. Unpack it to a folder you keep. |

The Linux builds need glibc 2.35 or newer. The Windows builds are not code-signed, so
SmartScreen may warn on the first start.

## Getting started

1. Optional: get a free [SteamGridDB API key](https://www.steamgriddb.com/profile/preferences/api)
   and paste it in **Settings**. Without a key, games are added without art.
2. On the **Import** tab, use **Find games…**, **Add folders…** or **Add executables…**.
   Tick the games you want and press **Import**. If Steam is running, SteamShelve closes
   it first: Steam rewrites its shortcut file when it exits.
3. Start Steam. The games are in your library.

To open SteamShelve from Big Picture or Game Mode, use **Settings → Add SteamShelve to
Steam**.

## Save sync

1. Open **Settings → Save sync** and follow the steps: storage, rclone, account, folder
   and device. **Install…** downloads [rclone](https://rclone.org/) if it is missing.
2. On the **Shortcuts** tab, click a game's **Saves** cell, check the save folder and
   press **Turn on sync**. Then press **Save**.

The game now starts through SteamShelve. It downloads the newest saves before the game
starts and uploads them after the game exits. When both copies changed, it asks which one
to keep. Saves are backed up before they are replaced.

- Google Drive needs your own client ID:
  [rclone's guide](https://rclone.org/drive/#making-your-own-client-id).
- On a new device, use **Settings → Transfer setup**. The export is encrypted with a
  password and contains your SteamGridDB key and cloud account sign-in.
- Save locations come from the [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest),
  with data from [PCGamingWiki](https://www.pcgamingwiki.com/). If a game is missing,
  the **Saves** panel can search for its save folder.
- Not supported: saves in the Windows registry, and two devices playing the same game at
  the same time.

<details>
<summary><b>Update and uninstall</b></summary>

Close the games that use save sync first.

- **Windows:** run the new installer.
- **AppImage:** open the new AppImage. If you installed a copy, use **Settings →
  Application menu → Install…** to update it. For portable use, you can then delete the
  old file.
- **Zip or tar.gz:** replace the files in the same folder.

If a synced shortcut points at an old location of the program, the **Shortcuts** tab
stages a fix. Close Steam and press **Save**.

To uninstall, turn off save sync for each game first, because synced shortcuts start the
game through SteamShelve. Then run the uninstaller (Windows) or delete the AppImage.

</details>

<details>
<summary><b>Where files are stored</b></summary>

| | Linux | Windows |
| --- | --- | --- |
| Settings | `~/.config/steamshelve/config.toml` | `%APPDATA%\steamshelve\config.toml` |
| Sync state, save backups, log | `~/.local/share/steamshelve/` | `%APPDATA%\steamshelve\` |
| rclone from **Install…** | `~/.local/share/steamshelve/rclone/` | `%LOCALAPPDATA%\steamshelve\rclone\` |
| rclone accounts | `~/.config/rclone/rclone.conf` | `%APPDATA%\rclone\rclone.conf` |

Updates and the uninstaller keep these files. Do not delete the sync state: without it,
the next sync of each game asks which copy to keep when the saves differ.

</details>

## Command line

| Command | Does |
| --- | --- |
| `steamshelve-cli add <EXE>... [--dry-run]` | Imports executables. |
| `steamshelve-cli scan <DIR>...` | Shows the games found in folders. Changes nothing. |
| `steamshelve-cli list` | Lists shortcuts as OK, broken or duplicate. |
| `steamshelve-cli status` | Shows the Steam install, users, libraries and whether Steam runs. |
| `steamshelve-cli sync [<ID>...] [--dry-run]` | Shows the sync state, or syncs the named games. |
| `steamshelve-cli config set-key <KEY>` | Stores a SteamGridDB API key. |

Global options: `--steam-dir <PATH>`, `--user <ID>`, `--verbose`.

## Build from source

Needs a stable Rust toolchain.

```sh
cargo build --release
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

This builds `steamshelve` (GUI) and `steamshelve-cli`.

## Development

SteamShelve is written in Rust. The desktop app and CLI share a core library that reads
and writes Steam shortcuts, manages artwork and backups, and syncs saves.

I designed the app and its architecture, built it with AI coding assistants, and tested
it on Linux, SteamOS and Windows. CI checks formatting, runs Clippy and tests the
workspace on Linux and Windows.

See the [contribution guide](CONTRIBUTING.md) to submit changes, the
[changelog](CHANGELOG.md) for release notes and the [security policy](SECURITY.md)
to report a vulnerability.

## Credits

Art from [SteamGridDB](https://www.steamgriddb.com/). Save locations from the
[Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest) and
[PCGamingWiki](https://www.pcgamingwiki.com/). Cloud storage through
[rclone](https://rclone.org/).

SteamShelve is an independent project, not affiliated with or endorsed by Valve
Corporation. Steam is a trademark of Valve Corporation.

## License

Copyright (C) 2026 Elle40-gh

SteamShelve is free software under the [GNU General Public License](LICENSE), version 3 or
any later version. It comes with no warranty. The licenses of the libraries and fonts it
contains are in [`THIRD-PARTY-LICENSES.txt`](THIRD-PARTY-LICENSES.txt).
