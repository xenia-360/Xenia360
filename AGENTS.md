# Xenia360 — Native Xbox 360 Dashboard Frontend for Xenia Canary

> This file contains the complete project specification and the working rules for
> any AI agent or developer continuing this project. Read `IMPLEMENTATION_PLAN.md`
> and `PROGRESS.md` before making changes.

## Mission

Create a complete native Windows frontend for **Xenia Canary** named **Xenia360**,
using **Rust** and **Slint**. The application must recreate the original Xbox 360
NXE dashboard experience, combined with XMB-style horizontal navigation. It should
feel like an actual gaming console operating system, not a generic emulator launcher.

## Visual design

- Fullscreen, borderless interface.
- Authentic Xbox 360-inspired green, silver, and dark color palette.
- Animated background waves and smooth screen transitions.
- Large horizontal game cover carousel with perspective, depth, shadows, and
  animated selection.
- Game-specific background artwork that smoothly changes when navigating between games.
- Modern, professional typography and clean layouts.
- Support for 1080p, 1440p, and 4K resolutions.
- Smooth 60 FPS animations.

## Dashboard sections

- Home
- My Games
- Favorites (recently played games are a row on Home, and My Games can
  sort by last played)
- Achievements
- Settings

## Game library

- Automatically discover games from user-selected directories.
- Support ISO, XEX, XBLA, and Games on Demand formats supported by Xenia Canary.
- Support Xbox LIVE Indie Games (XNA), which run only in Xenia Edge. Never start
  one in Xenia Canary.
- Automatically retrieve game covers, background artwork, descriptions, release
  dates, developers, publishers, genres, and compatibility information.
- Identify games using their Xbox 360 Title IDs whenever possible.
- Support carousel and grid views.
- Include searching, sorting, filtering, favorites, and playtime tracking.
- Cache artwork and metadata locally using SQLite.
- Support offline browsing.

## Xbox controller support

- Implement native Windows XInput.
- Every screen, menu, dialog, and setting must be fully navigable using an
  Xbox controller.
- D-pad and left stick for navigation.
- A to select or launch.
- B to go back.
- X for game details.
- Y for search.
- LB and RB to switch dashboard sections.
- Automatic controller detection, reconnection, dead zones, and directional repeat.
- Include a controller-operated on-screen keyboard.

## Xenia Canary integration

- Automatically detect Xenia Canary or allow manual executable selection.
- Launch games directly through the emulator using verified command-line arguments.
- Support global and per-game emulator configurations.
- Integrate compatible Xenia Canary game patches.
- Minimize or hide the dashboard during gameplay.
- Allow Xenia to handle controller input natively without interference.
- Automatically restore the dashboard when the emulator closes.
- Restore the previously selected game.
- Include a configurable controller combination to gracefully exit gameplay and
  return to the dashboard.
- Preserve existing emulator configurations and saved games.

## Development requirements

- Use Rust, Slint, native XInput, SQLite, Tokio, and Reqwest.
- Use hardware-accelerated rendering.
- Keep CPU, GPU, and memory consumption low.
- Perform background tasks asynchronously.
- Use a modular, maintainable architecture.
- Verify actual dependency APIs and Xenia Canary configuration options.
- Do not invent APIs, configuration keys, or metadata endpoints.
- Do not create nonfunctional buttons or placeholder features.
- Handle errors gracefully.
- Do not use Electron or browser-based interfaces.

## Development workflow

- Project directory with `AGENTS.md`, `IMPLEMENTATION_PLAN.md`, `PROGRESS.md`
  to maintain development continuity across sessions.
- Implement incrementally, compiling and testing each major component before
  proceeding. Fix compilation errors and update the progress file regularly.
- The visual quality is extremely important. Research the original Xbox 360 NXE
  dashboard and reproduce its visual personality, horizontal navigation, animated
  transitions, and immersive console experience as closely as possible using
  original or appropriately licensed assets.
- Do not just provide instructions, explanations, or code snippets — create the
  actual application.

## Target platform & toolchain

- Primary target: `x86_64-pc-windows-msvc` (Windows 10/11).
- Development host: Linux (Bazzite/Fedora). Native `cargo check`/`cargo test`
  for cross-platform logic; `cargo check --target x86_64-pc-windows-msvc` for
  Windows-specific code paths (XInput etc.). Final linking/testing on Windows.
- Rust edition 2021 (stable toolchain installed at `~/.cargo/bin`).

## Architecture overview

```
src/
  main.rs            — entry point: tokio runtime + Slint event loop bootstrap
  ui/                — Slint files (.slint) and generated-component glue
  app/               — Slint callback wiring, view state machine
  library/
    scanner.rs       — game discovery from user directories (XEX/ISO/XBLA/GOD)
    titleid.rs       — Title ID extraction & normalization
    indie.rs         — Xbox LIVE Indie Game packages (GameInfo.xml)
    metadata.rs      — async metadata/cover fetch (pluggable providers)
    cache.rs         — SQLite schema, artwork cache, playtime tracking
  emulator/
    xenia.rs         — detection, CLI arg construction, launch/monitor process
    indie.rs         — what indie games need in Xenia Edge, and installing them
    config.rs        — global + per-game config handling (preserving user files)
  controller/
    xinput.rs        — native XInput (Windows) + fallback stub elsewhere
    keyboard.rs      — on-screen keyboard controller navigation
  config.rs          — application settings persistence
  portable.rs        — portable mode: all data in the program's own folder
  assets/            — bundled UI assets (fonts, images)
```

## Non-negotiable rules for agents

1. Keep `cargo check` green for both native and Windows targets at every step.
2. Update `PROGRESS.md` after every meaningful change.
3. Never invent dependency APIs — verify with Context7/docs/source before use.
4. Never invent Xenia CLI flags or metadata endpoints — verify against real
   Xenia Canary documentation/source and real metadata sources.
5. All UI strings/colors flow through the Slint design system defined in
   `ui/theme.slint` (or equivalent) — no ad-hoc colors in components.
6. Background work (scanning, fetching) runs on Tokio; the UI thread stays free.