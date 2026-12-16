<div align="center">

# XSEmu

**A Windows launcher for Xbox Series X|S (GDK) games and the runners that play them.**

**[Download XSEmu Launcher](https://github.com/zortos293/XSEmu/releases)**

[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)
[![Launcher: Qt 6](https://img.shields.io/badge/launcher-Qt%206-41CD52?logo=qt)](launcher/README.md)
[![Platform: Windows x64](https://img.shields.io/badge/platform-Windows%20x64-0078D6)](#requirements)
[![Status: experimental](https://img.shields.io/badge/status-experimental-red)](#status)

</div>

> **XSEmu Core is discontinued.** Development stopped on 7 December 2026 for lack of funding; the project is run by a student and funded only by donations. The last build rendered the in-game scene for the first time. XSEmu Launcher remains in active development, with support for multiple cores, per-core mod support, save transfer between cores and detection of existing installs.
>
> **This fork restarts XSEmu Core development (2026-12-16).** [docs/core/ROADMAP.md](docs/core/ROADMAP.md) has where it stands and the milestones.

XSEmu Launcher is the desktop app. Add your game folders, browse your library, and pick which
runner plays each game. The launcher installs community runners on request, each pinned to a
release or commit and checked against its SHA-256, shows which ones offer a shader pre-cache, moves
saves between them, and updates itself. When a runner's GitHub or Codeberg home is down, blocked or
gone, the launcher fetches it from that project's copy on [the community mirror](https://gtahub.st) instead,
held to the same SHA-256 or commit.

![XSEmu Launcher Library page with the Jump back in banner and the game grid](assets/readme/launcher-library.png)

<details>
<summary>Runner picker design preview</summary>

![XSEmu Launcher runner picker design on a fictional game's details page](assets/readme/launcher-runner-picker.png)

</details>

**XSEmu Core** was being rebuilt from scratch as a general Xbox Series → Windows translation layer;
it is discontinued (see the notice above). No Core ships and every game runs with a runner. The earlier Cores (the XCL-based one
in `crates/` and the VIctory-NVIDIA import in `core/`) were removed on 2026-12-02; git history keeps
them (`987651c` is the last commit with both).

## Get started

1. Download and extract `XSEmuLauncher-windows.zip` from
   [Releases](https://github.com/zortos293/XSEmu/releases).
2. Open `XSEmuLauncher/bin/XSEmuLauncher.exe`.
3. Add a game folder. Quick Start recommends a runner for your GPU; install
   it, then launch the game from **Library**. **Runners** lists the others.
   For runners that require mesh shaders, Quick Start checks Direct3D 12 on
   Windows and falls back to the GPU name if the system cannot report support.

Coming from 0.3.0: a game that was set to XSEmu Core now runs with your default runner, or the first
runner you have installed; with none installed, Play asks you to pick one. Your settings stay as
they were, and the old Cores' saves show on **Saves**, ready to transfer to a runner.

## Status

XSEmu is experimental software. Runners are third-party programs with their own compatibility and
their own bugs; this repository makes no compatibility claims for any title.

Runners and the parts they bring (NVIDIA DLSS, AMD FidelityFX, Intel XeSS, Microsoft's Agility SDK
and others) come from their authors and vendors under their own licences and terms, not from XSEmu.
Before the launcher installs, updates or adopts a runner from its list, it lists those terms with a
link to each text (or says the licence is unknown, where nobody knows it), and you must accept them;
it asks again only when they change. A runner you add yourself comes under its own repository's terms. Each runner's card on
**Runners** lists them too.

## Requirements

XSEmu Launcher runs on Windows 10 or 11, x64. Each runner lists its own needs on its card (GPU
vendor, VRAM, the Direct3D 12 runtime on Windows 10). Runners that build from source need the
toolchains the Runners page names (Git, Rust, the Visual Studio C++ build tools); the launcher can
install them.

## Build and test

See the [launcher guide](launcher/README.md#build). In short, on Linux:

```sh
cmake -S launcher -B build -G Ninja -DCMAKE_BUILD_TYPE=Debug
cmake --build build
(cd build && QT_QPA_PLATFORM=offscreen ctest --output-on-failure)
python3 -m unittest discover -s scripts -p 'test_*.py'
```

[AGENTS.md](AGENTS.md) maps the repository: what each folder is for and where its tests live.

## Repository layout

| Path | Contents |
|---|---|
| [`launcher/`](launcher/) | XSEmu Launcher, the Qt desktop app: library, runners, saves, settings, updates. |
| `core/` | The discontinued XSEmu Core's code, unmaintained. |
| [`docs/`](docs/) | The launcher protocol and the save formats. |
| [`scripts/`](scripts/) | Release packaging, runner pinning, the PR check. |
| [`tools/sgdb-proxy/`](tools/sgdb-proxy/) | The SteamGridDB proxy the launcher's cover art goes through. |
| `assets/` | Logo and README images. |

## Upstream and licence

XSEmu is licensed under [GPL-3.0-or-later](LICENSE). It started from
[XCL](https://github.com/xcl-dev/xcl) and later carried an import of VIctory-NVIDIA; both are gone from
the tree now, and [UPSTREAM.md](UPSTREAM.md) says where they live in the history. Third-party sources
and the runners the launcher fetches are listed with their licences in
[THIRD_PARTY.md](THIRD_PARTY.md), and each runner's terms, the ones the launcher asks you to accept,
are its `terms` in [runners/catalog.json](runners/catalog.json). Code ported from another project carries a provenance note in the
file.

## Legal

XSEmu is not affiliated with or endorsed by Microsoft or AMD. Xbox is a
trademark of Microsoft.

- This repository contains no game files, console firmware, SDK headers or
  binaries, keys, or dumps. Do not commit or share any of them.
- XSEmu does not decrypt packages and does not bypass DRM.
- Runners run title code natively on your PC and are not a security sandbox. Run only titles and
  runners you trust.
