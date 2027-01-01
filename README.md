# platformer-core

<p align="center">
  <img src="assets/platform-core.jpg" alt="platformer-core — Rust + Bevy 2D platformer engine library" width="500">
</p>

A reusable **Bevy `0.20.1`** library for 2D platformers. It contains only game-agnostic building blocks—physics, maps, destruction, ropes, pathfinding, input, local co-op, online multiplayer, post-processing shaders, audio, cutscenes, remote asset streaming, and saves—with no game-specific assets, rules, or content.

- **Repository:** <https://github.com/SandQuattro/platform-core>
- **Rust:** `1.100.0` (Edition `2024`, pinned in `rust-toolchain.toml`)
- **Bevy:** `=0.20.1` (`2d`, `bevy_audio`, `wav`)
- **Detailed API & usage guide:** [docs/COMPONENTS.md](docs/COMPONENTS.md)

---

## Quick Start

### 1. Add the dependency

Games pin an explicit release tag so upstream updates are opt-in:

```toml
[dependencies]
bevy = { version = "=0.20.1", default-features = false, features = ["2d", "bevy_audio", "wav"] }
platformer-core = { git = "https://github.com/SandQuattro/platform-core", tag = "v0.32.0" }
```

To test local changes in a game before cutting a new tag, add a temporary patch (do not commit it):

```toml
[patch."https://github.com/SandQuattro/platform-core"]
platformer-core = { path = "../platformer-core" }
```

### 2. Feature flags

| Feature | Default | Dependencies | Enables |
| :--- | :---: | :--- | :--- |
| `remote_assets` | Yes | `ureq`, `flate2`, `tar`, `sha2` | `remote_assets` module (`AssetBootstrapPlugin`, HTTPS pack sync, SHA-256 verification) |
| `net_tls` | Yes | `rustls`, `rustls-pki-types`, `webpki-roots` | `wss://` TLS support inside `net::ws_bridge` (`WsClientBridge`) |

To disable optional features (for a minimal offline build):

```toml
platformer-core = { git = "https://github.com/SandQuattro/platform-core", tag = "v0.32.0", default-features = false }
```

### 3. Wire plugins into Bevy

```rust
use bevy::prelude::*;
use platformer_core::{
    CoreSystemSet, PlatformerCorePlugin,
    air::AirPlugin,
    distortion::DistortionRenderPlugin,
    glow::GlowRenderPlugin,
    grade::GradeRenderPlugin,
    heat_haze::HeatHazeRenderPlugin,
    sway::SwayRenderPlugin,
    window::WindowControlsPlugin,
};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        // Core headless-safe systems (physics, camera, ropes, sway, particles, sound, cutscenes, hot reload)
        .add_plugins(PlatformerCorePlugin)
        // Optional window and GPU render plugins
        .add_plugins((
            WindowControlsPlugin::maximized(),
            AirPlugin,
            SwayRenderPlugin,
            DistortionRenderPlugin,
            HeatHazeRenderPlugin,
            GradeRenderPlugin,
            GlowRenderPlugin,
        ))
        // Write player MoveInput in CoreSystemSet::Input so Interact & Physics see it on the same frame
        .add_systems(Update, my_input_system.in_set(CoreSystemSet::Input))
        .run();
}
```

### Execution order (`CoreSystemSet`)

`PlatformerCorePlugin` chains six system sets on `Update`:

```text
HotReload ──▶ Input ──▶ Interact ──▶ Cutscene ──▶ Physics ──▶ Camera ──▶ (Distortion + Sound)
```

- Write gameplay controls (`MoveInput`, `CutsceneInput`) during `CoreSystemSet::Input`.
- Gameplay interactions, physics, ropes, sway, and particles automatically pause while a `CutsceneDirector` cutscene is active.
- `PlatformerCorePlugin` runs without render or audio plugins, making it suitable for headless unit/e2e tests.

---

## Components Overview

For full API breakdowns, setup steps, and code examples for every module, see **[docs/COMPONENTS.md](docs/COMPONENTS.md)**.

### World, Maps & Physics

| Module | Plugin / Entry Point | Purpose |
| :--- | :--- | :--- |
| [`tilemap`](docs/COMPONENTS.md#tilemap) | `TileMap`, `WorldMap`, `raycast` | Editor-independent Y-up pixel tile grid (`Solid`, `OneWay`, `Ladder`, `Hazard`), visual tile spawning, and tile raycasting. |
| [`autotile`](docs/COMPONENTS.md#autotile) | `surrounds_mask`, `cardinal_fallback`, `neighborhood_3x3` | 8-neighbor (`256-mask`) and 4-neighbor autotiling bitmasks plus 3×3 dirty neighborhood iteration. |
| [`ldtk`](docs/COMPONENTS.md#ldtk) | `load_ldtk`, `LdtkMapping` | LDtk v1.5.3 (`.ldtk`) single-world map loader producing a `WorldMap`. |
| [`tiled`](docs/COMPONENTS.md#tiled) | `load_tiled`, `TiledMapping` | Tiled JSON (`.tmj` / `.json`) finite orthogonal map loader with embedded or external tilesets. |
| [`physics`](docs/COMPONENTS.md#physics) | `PlatformerBody`, `PhysicsConfig`, `Motion` | Deterministic 60 Hz swept AABB tile physics with frame interpolation, ledge grab/climb, ladders, moving/one-way decks, crouch, and roll. |
| [`destruct`](docs/COMPONENTS.md#destruct) | `Blast`, `Pictures`, `Steel`, `Torn` | Destructible 2D pixel-and-tile worlds: blast holes in both `TileMap` and RGBA layers, steel masks, detached island collapse, pixel chips, and RLE save/load. |
| [`fire`](docs/COMPONENTS.md#fire) | `FireGrid`, `BlockFire`, `FireConfig`, `radial_ray_blocks` | Tile-based block fire propagation, burn timers, neighbor spread, and cardinal/radial ignition rays. |
| [`collapse`](docs/COMPONENTS.md#collapse) | `BrokenBlock`, `CollapseFollows`, `step_shaking_timers`, `drain_ready_broken` | Delayed tile-collapse propagation queues and shaking loose-block timers. |
| [`pathing`](docs/COMPONENTS.md#pathing) | `find_path`, `PathAgent`, `PathGrid` | 2D platformer grid A* pathfinding and waypoint steering (walking, jumping, ledge drops, ladders, wall climbing, ceiling crawling). |
| [`hearing`](docs/COMPONENTS.md#hearing) | `Doubts`, `Doubt`, `is_behind`, `side_of` | Stealth/suspicious AI sound-reaction queue (pause, question bubble, turn toward sound, sight scan, investigate grid cell). |

### Gameplay Mechanics & Narrative

| Module | Plugin / Entry Point | Purpose |
| :--- | :--- | :--- |
| [`interact`](docs/COMPONENTS.md#interact) | `PickupItem`, `Interactable`, `Elevator`, `TriggerVolume` | Map entities: pickups, inventory, switches, locked doors, elevators (`ElevatorDeck`), teleporters, trigger volumes, and scene actions. |
| [`rope`](docs/COMPONENTS.md#rope) | `Rope`, `RopeClimber` | Verlet rope chains pinned to world anchors that swing, carry climbing bodies, and can be cut segment-by-segment. |
| [`bridge`](docs/COMPONENTS.md#bridge) | `Bridge`, `Deck` | Rope-supported bridges stamping solid decks onto `TileMap` that collapse unsupported spans when ropes or posts break. |
| [`chains`](docs/COMPONENTS.md#chains) | `Bouncy`, `ChainLink`, `ChainLinkState`, `step_chain_collapse` | Vertical hanging chains with damped step-on bounce physics, weak-link selection, and cascading top-to-bottom collapse. |
| [`zipline`](docs/COMPONENTS.md#zipline) | `ZiplineCable`, `ZiplineRider`, `ZiplineDetach`, `cable_y_at` | Zipline cable catch, gravity sliding, hand-over-hand climbing, dynamic sag/bending, and detach velocity impulses. |
| [`combat`](docs/COMPONENTS.md#combat) | `Shell`, `first_shell_hit`, `point_to_segment_dist`, `BeamState`, `LaserPhase` | Rounded-box/circle colliders, swept hit sampling, stepped raycasts, and telegraphed `Charging -> Firing -> Dissipating` beams. |
| [`hazards`](docs/COMPONENTS.md#hazards) | `step_mine_fuse`, `is_feet_over_mine`, `find_mine_candidates`, `advance_roll_frame` | Proximity land-mine fuse/placement state machine, distance-driven rolling boulder frame stepping, and vertical bounce math. |
| [`cutscene`](docs/COMPONENTS.md#cutscene) | `CutsceneLibrary`, `CutsceneDirector`, `PlayCutsceneEvent` | Data-driven letterboxed `.cutscene.json` playback with image layers, vector polygons, frame films, dialogue, fades, and SFX cues. |
| [`curve`](docs/COMPONENTS.md#curve) | `Keyframe`, `Easing`, `sample_eased_curve` | Linear and eased keyframe curve evaluation (`Linear`, `EaseIn`, `EaseOut`, `EaseInOut`, `Step`). |

### Input, Local Co-op & Online Multiplayer

| Module | Plugin / Entry Point | Purpose |
| :--- | :--- | :--- |
| [`input`](docs/COMPONENTS.md#input) | `KeyMap<N>`, `GamepadSample`, `LocalInputSlots` | Swap-on-conflict rebindable keyboard maps (with JSON persistence), deadzone-filtered gamepad sampling, and 1–4 local player device assignment. |
| [`coop`](docs/COMPONENTS.md#coop) | `PlayerSlot`, `CoopRoster`, `coop_camera_focus`, `step_offscreen_leash` | 2–4 player local co-op: slot identity, FIFO death-order revival queue, multi-target camera bounds/focus, offscreen catch-up leash, and 4-corner HUD anchors. |
| [`net`](docs/COMPONENTS.md#net) | `UdpNetPeer`, `InterpBuffer`, `InputHistory`, `TailscaleInfo`, `WsHostBridge`, `UdpRelayServer` | Dependency-light LAN / Direct-IP / Tailscale / WebSocket Funnel / VPS Relay UDP multiplayer with reliable & unreliable channels, MTU chunking, session filtering, client prediction, interpolation, lobby state, and chat log. |

### Camera, VFX, Shaders & UI

| Module | Plugin / Entry Point | Purpose |
| :--- | :--- | :--- |
| [`camera`](docs/COMPONENTS.md#camera) | `CameraRig`, `CameraTarget`, `CameraShake` | Smooth-follow and room-snap 2D cameras with room transitions, pixel viewport resolution, and trauma shake. |
| [`layers`](docs/COMPONENTS.md#layers) | `LayersPlugin`, `Layer`, `LayerDepths`, `spawn_layer_cameras` | 4-camera Z-band render layer router (`Backdrop`, `World`, `Front`, `Overlay`) keeping world post-FX isolated from HUD/overlays. |
| [`parallax`](docs/COMPONENTS.md#parallax) | `ParallaxLayer`, `ParallaxCamera`, `ParallaxXOffset`, `update_parallax_layers` | Camera-following 2D parallax layers with wind drift, piecewise depth mapping (`interpolate_depth`), and deterministic scatter RNG (`Lcg`, `hash_unit`). |
| [`force_field`](docs/COMPONENTS.md#force_field) | `ForceFieldRenderPlugin`, `ForceFieldMaterial`, `decode_uv2_mesh` | Embedded WGSL animated fresnel force-field shader (`Material2d`), repeating raw texture helper, and UV2 mesh decoder. |
| [`sway`](docs/COMPONENTS.md#sway) | `Sway`, `Wind`, `Shock`, `SwayRenderPlugin` | Spring-damped foliage/rope sway driven by wind, passing bodies, and radial shock fronts, with optional GPU bend shader (`SwayMaterial`). |
| [`particles`](docs/COMPONENTS.md#particles) | `Debris`, `Liquid`, `LiquidDrop`, `Stain`, `Drip` | Bouncing debris, torn bleeding parts, liquid droplets that splash and stain tiles, and dripping wet ceilings. |
| [`air`](docs/COMPONENTS.md#air) | `AirPlugin`, `AirConfig`, `AirShedder` | Camera-wrapping ambient dust/pollen motes and tumbling drifters shed from foliage. |
| [`rain`](docs/COMPONENTS.md#rain) | `RainVeil`, `RainShower`, `sync_rain_showers` | Layered 2D velocity-stretched rain streaks rendered as dynamic meshes that collide with roofs and floors. |
| [`weather`](docs/COMPONENTS.md#weather) | `Shift`, `ScreenFlash`, `LightningStorm`, `TimeSlowBlend`, `step_glow` | Weather transition helpers: value crossfades, full-screen flash decay, thunderstorm lightning cadence, bloom smoothing, and slow-mo LUT blend. |
| [`distortion`](docs/COMPONENTS.md#distortion) | `DistortionRenderPlugin`, `DistortionWaves` | Fullscreen radial space-warp shockwave and inward-pinch lensing post-process pass (up to 4 concurrent waves). |
| [`heat_haze`](docs/COMPONENTS.md#heat_haze) | `HeatHazeRenderPlugin`, `Haze`, `HeatHazeNoise` | Fullscreen shimmering heat-haze distortion above fires, vents, or lava (up to 8 world-space emitters). |
| [`grade`](docs/COMPONENTS.md#grade) | `GradeRenderPlugin`, `Grade`, `GradeTables` | Fullscreen 3D-LUT color grading and lighting-tint post-process pass with smooth LUT blending. |
| [`glow`](docs/COMPONENTS.md#glow) | `GlowRenderPlugin`, `Glow`, `CardLook` | Multi-pass sRGB 2D bloom/glow and optional card vignette post-process pass. |
| [`health_bar`](docs/COMPONENTS.md#health_bar) | `HealthBar`, `HealthBarStyle`, `spawn_health_bar` | Arcade boss health bar with delayed trailing damage gauge and post-death hide countdown. |

### Assets, Audio, Persistence & Tooling

| Module | Plugin / Entry Point | Purpose |
| :--- | :--- | :--- |
| [`assets`](docs/COMPONENTS.md#assets) | `PngAssetCache`, `SpriteSheet`, `Canvas`, `BitmapFont` | Synchronous PNG loading with hot-reloadable handles, sprite sheet slicing, RGBA pixel canvases, and bitmap font rendering. |
| [`remote_assets`](docs/COMPONENTS.md#remote_assets) | `AssetBootstrapPlugin`, `AssetSpec`, `sync_packs` | Portable asset directory discovery and on-demand HTTPS/S3/R2 `.tar.gz` pack downloader (4-thread parallel sync, HTTP `Range` resume, exponential-backoff retries, SHA-256 verification, live throughput HUD, and embedded Bevy setup UI; `feature = "remote_assets"`). |
| [`sound`](docs/COMPONENTS.md#sound) | `PlaySound`, `Hum`, `Hearing`, `MusicFade` | Distance-attenuated one-shot and looping level audio (paused during time freeze, silenced during cutscenes), PCM WAV validation, and background music crossfades. |
| [`footsteps`](docs/COMPONENTS.md#footsteps) | `SurfaceKind`, `TreadMove`, `VoiceCooldowns`, `probe_wall_beside` | Surface-aware footstep/movement classification, voice cooldown rate-limiting, and solid-tile surface probes. |
| [`saves`](docs/COMPONENTS.md#saves) | `SaveFile` | Atomic JSON save files in OS user config/data directories that preserve corrupt files by setting them aside. |
| [`json`](docs/COMPONENTS.md#json) | `parse_json`, `JsonValue` | Strict, zero-dependency RFC 8259 JSON parser and serializer. |
| [`hot_reload`](docs/COMPONENTS.md#hot_reload) | `HotReloadWatcher`, `ReloadEvent` | Live file polling and atomic hot reload for maps, cutscenes, and PNG images while the game runs. |
| [`window`](docs/COMPONENTS.md#window) | `WindowControlsPlugin`, `initial_window_mode` | Environment-driven borderless fullscreen, runtime `F11` / `Alt+Enter` / `Cmd+F` fullscreen toggle, and startup maximization. |
| [`capture`](docs/COMPONENTS.md#capture) | `Capture`, `parse_steps` | Headless offscreen frame capture driven by scripted key sequences from environment variables for automated visual testing. |
| [`editor`](docs/COMPONENTS.md#editor) | `EditorTool`, `GridHistory`, `paint_rect_u8`, `flood_fill_u8`, `ProcgenRng` | 2D level editor tools, tile/entity brushes, bounded Undo/Redo stack, rectangle & flood-fill grid brushes, and deterministic procgen RNG. |

---

## Development & Checks

Run all checks before tagging a release:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
```
