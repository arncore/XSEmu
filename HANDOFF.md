> 2026-12-16: XSEmu Core development restarts on this fork; [docs/core/ROADMAP.md](docs/core/ROADMAP.md) has the plan.
> (2026-12-07: upstream discontinued the Core. The launcher continued.)

# XSEmu – handoff (2026-12-02)

## State

- The repository is the launcher (`launcher/`), its scripts, docs and CI. `AGENTS.md` maps every folder.
- Both earlier Cores are gone: the XCL-based legacy Core (`crates/`, the root Cargo workspace,
  `tests/`) and the VIctory-NVIDIA import (`core/`). `UPSTREAM.md` says where they are in the history;
  the XCL-era notes that used to fill this file are at `git show 987651c:HANDOFF.md`.
- The launcher is runner-only. A game runs with its own choice, else the default runner, else the
  first installed runner; with none, Play asks the player to pick one. Choices saved for a Core by
  0.3.0 stay in `settings.ini` and are passed over. The Cores' save folders stay on Saves as transfer
  sources.
- Releases publish `XSEmuLauncher-windows.zip` and `xsemu-manifest.json` (schema 1, a `launcher`
  entry only). Launchers up to 0.3.0 read that manifest and update the launcher; their `core\`
  folder is left as it was.

## Kept for the new Core

The launcher's protocol path stays compiled and tested, so the new XSEmu Core can be embedded the
way the legacy Core was: `--host-hwnd`, `--control-pipe`, the JSON-lines protocol in
`docs/launcher-protocol.md`, `EmulatorController`, `Protocol.{h,cpp}`, the in-game view's host
widget and the F3 overlay round trip, plus the built-in warm-up, all exercised by `fake-xsemu` in
`tst_protocol`, `tst_controllers` and `tst_ingame`. The protocol Core is a runner only while
`XSEMU_EMULATOR` names its program (`Runners::kProtocolCore`, "XSEmu Core (development)"). The
Settings sections that configure it (Graphics, Shaders, Overlay, Input, Network, Logs, Run profile)
and the per-game `xcl.toml` overrides are still there and still say "XSEmu Core"; the new Core's
protocol v2 settings messages replace them.

## Next

- `core/`: the new XSEmu Core, built from scratch (its thread owns the `core/` section of
  `AGENTS.md`). When it ships, decide how the launcher offers it (the `XSEMU_EMULATOR` gate in
  `Runners::build()`), and add its CI and release steps.
