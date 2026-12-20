<div align="center">

<img src="public/memory-forge.svg" alt="Memory Forge" width="92" />

# Memory Forge

**Unofficial enhanced edition · Manage local and remote Codex conversations from Windows**

![Release v1.0.0](docs/badges/version.svg) ![Windows x64](docs/badges/platform.svg) [![License MIT](docs/badges/license.svg)](LICENSE)

[GitHub](https://github.com/wuyt1999/memory-forge-rs) · [Gitee](https://gitee.com/wuyutian1999/memory-forge-rs) · [简体中文](README.md) · [User guide](docs/USER_GUIDE_EN.md) · [Changes](CHANGELOG.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

</div>

Switch between your PC and Linux servers, find a conversation by project or title, and open just the thread you need. Edit eligible messages in place and recover earlier versions from backups.

## Download for Windows x64

| Source | Portable app | Optional checksum | Release history |
|---|---|---|---|
| GitHub | **[Download v1.0.0 ZIP](https://github.com/wuyt1999/memory-forge-rs/releases/download/v1.0.0/Memory-Forge-v1.0.0-windows-x64.zip)** | [SHA-256](https://github.com/wuyt1999/memory-forge-rs/releases/download/v1.0.0/Memory-Forge-v1.0.0-windows-x64.zip.sha256) | [All releases](https://github.com/wuyt1999/memory-forge-rs/releases) |
| Gitee | **[Download v1.0.0 ZIP](https://gitee.com/wuyutian1999/memory-forge-rs/releases/download/v1.0.0/Memory-Forge-v1.0.0-windows-x64.zip)** | [SHA-256](https://gitee.com/wuyutian1999/memory-forge-rs/releases/download/v1.0.0/Memory-Forge-v1.0.0-windows-x64.zip.sha256) | [All releases](https://gitee.com/wuyutian1999/memory-forge-rs/releases) |

Both sites provide identical files. Extract the ZIP into a new folder and run `Memory Forge.exe`. Close any previous version before upgrading. The automatically generated source archives do not include the executable.

**Yutian** independently maintains this edition based on [Memory Forge v4.0.0-beta.1](https://github.com/voidcraft-dev/memory-forge-rs/tree/7b1f1d604e8c949fa6d8269e5eae6c1ff71059ce) by **VoidCraft**. It retains the original name and icon.

![Remote Codex conversations grouped by project with one reply expanded](docs/images/sessions.png)

*Screenshots show the actual interface in Chinese with synthetic hosts, projects, messages and backups.*

## Capabilities

| Task | Local Codex | Codex over SSH |
|---|---|---|
| Find conversations | Native titles, project folders and search | Titles first, project discovery in the background, optional full-text search |
| Read long threads | User timestamps and collapsible GPT replies | Start at the latest messages and load earlier ones |
| Search compressed files | Read-only access to `.jsonl.zst` | Stream decompressed data without rewriting the source |
| Correct ordinary records | Opt in to editing and restore individual messages from edit history | Check file identity and use, back up before writing and restore an entire session |

Upstream supports multiple AI tools. This edition exposes Codex only and retains the other adapters in source. Local Codex archives are read-only. Editing a transcript does not automatically update a running model’s context, earlier replies or separate long-term memories.

## First steps

1. **Local only** — Choose the Codex root containing `sessions`. Start with **Allow read-only access**. Enable editing separately after checking the folder.
2. **Remote only** — Choose **SSH only**, then **Manage remote servers**. Add a server or import a static SSH alias. Check both public key fingerprints before connecting.
3. **First edit** — Use a disposable thread. Check the active source, double-click an editable message, compare the original and save. If the outcome is unknown, inspect the record and backups before taking further action.

![SSH profiles with two verified servers and one unverified server](docs/images/servers.png)

Browsing uses OpenSSH and SFTP. The remote machine needs no graphical desktop, extra listening port or new resident service. Remote writes require Python 3 and compatible Linux file protections. Temporary archiving has [additional requirements](docs/USER_GUIDE_EN.md#edit).

[Connection guide](docs/USER_GUIDE_EN.md#connect) · [Search and visibility](docs/USER_GUIDE_EN.md#browse) · [Edit and restore](docs/USER_GUIDE_EN.md#edit) · [Troubleshooting](docs/USER_GUIDE_EN.md#faq)

## Development and credits

Use the [development setup](CONTRIBUTING.md#setup) to try synthetic sessions. Read the [security guide](SECURITY.md) before reporting issues. Keep real transcripts, private keys, databases and company host details out of reports.

Thanks to [VoidCraft](https://github.com/voidcraft-dev) and the original contributors. The [MIT license](LICENSE) is preserved. See the [third-party notices](THIRD_PARTY_NOTICES.txt) and [review scope](docs/DEPENDENCIES.md) for component licenses.
