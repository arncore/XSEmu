# XSEmu Core: restarting development

Status: 2026-12-16. The Core was discontinued upstream on 2026-12-07. This fork picks it up again,
with the same design ([ARCHITECTURE.md](ARCHITECTURE.md)) and the same rules (no title-specific code,
no game data, keys or SDK files in the tree).

## The approach, in one paragraph

An Xbox Series title is an x64 Windows-family executable. The Core runs that code natively on the
PC's CPU and supplies everything the console's OS gives it: the loader and the kernel surface
(threads, memory, files, time), the console-only modules (`xmem`, `xg_xs`, `xcrdapi`, `acphal`,
`xapu`, `xgameruntime`, ...), and above all the console's graphics API, D3D12.X, which it translates
to the PC's D3D12, with the console GPU's GFX10 shaders recompiled to DXIL. Nothing is interpreted
or recompiled on the CPU side. This is the design the Core was already built on.

## How this relates to the runners

The runners in `runners/catalog.json` take the same approach, are further along, and can be played
with the launcher today. The Core is a separate, general implementation: it gives XSEmu an engine
of its own, with the overlay, telemetry and memory budget its design asks for. It does not take code
from the runners.

## Where the Core stood on 2026-12-07

- Phases 1 and 2 are built: telemetry, settings, the F3 overlay, the shell, the loader with its
  import census, address-space reservation and the crash handler.
- Phases 3 to 7 are partly built: the kernel's binding order and TLS, write tracking, the D3D12.X
  device, lists, queues, fences, resources, descriptors, presentation and pacing, compute and
  graphics pipelines with GFX10 to DXIL translation, GameInput, DirectStorage with BCPack, and audio.
- Upstream's last notes say a run reached the first in-game scene.
- On Linux, `cargo test --workspace` passes all 942 tests at the fork's start.

## Milestones

The levels are section 9.1's: L0 loads, L1 boots (first present), L2 menus, L3 in game, L4 plays
through.

| # | Milestone | Done when |
|---|---|---|
| M0 | Development PC ready | `xsemu-core` builds in release on the Windows test PC, the workspace tests pass there, and the harness draws on its GPU. |
| M1 | Baseline run | The title's `inspect` census is recorded: imports bound, from a DLL the title ships, from the host, trapped. A `run` with `--grab` is recorded with the stop it reaches and the overlay's Title panel. |
| M2 | Close the traps (L0 to L1) | Every import the run reaches is implemented or a counted, named stub. The title presents its first frame. |
| M3 | Graphics path (L1 to L2) | The rest of the D3D12.X method tables, the packet path, graphics pipelines and the format and tiling cases the title uses. Menus draw correctly and take input. |
| M4 | Audio, storage and input complete (L2) | Menus are interactive with sound and DirectStorage serves every request without a refusal. |
| M5 | In game (L3) | The title loads into play at a playable frame rate on the test PC, with a warm pipeline cache. |
| M6 | Launcher ships the Core | Release builds and CI for `xsemu-core`, and the launcher offers it as a runner without `XSEMU_EMULATOR`. |

Each milestone is a set of small PRs, one missing piece each, as CONTRIBUTING.md asks. Each one
names the stop it moves past and shows the run that proves it.

## How a run is tested

Runs happen on a Windows PC with the title's folder from the developer's own console. The tree
holds no part of it, and logs or grabs that quote title data stay out of PRs. The test PC at the
restart: Windows 11 x64, AMD Ryzen 9 3900X, NVIDIA RTX 3090 (24 GB), 128 GB RAM.

```powershell
cargo build --release -p xsemu-core                     # from core\, in a VS x64 developer shell
target\release\xsemu-core.exe inspect <game folder>     # M1: the import census
target\release\xsemu-core.exe run --grab grabs --grab-at 10,30,60 <game folder>
```

The run stops with `title called <module>!<function>, which the Core doesn't implement`, or with a
crash report naming the module and offset. That stop is the next PR's subject.
