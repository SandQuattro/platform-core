# platformer-core Component Reference

This guide documents every module, plugin, resource, and component in `platformer-core`, explaining what each building block is for, how to wire it into a Bevy `0.20.1` app, and how to use it.

## Table of Contents

1. [Core Plugin & System Sets](#core-plugin--system-sets)
2. [World, Maps & Physics](#world-maps--physics)
   - [`tilemap`](#tilemap)
   - [`autotile`](#autotile)
   - [`ldtk`](#ldtk)
   - [`tiled`](#tiled)
   - [`physics`](#physics)
   - [`destruct`](#destruct)
   - [`fire`](#fire)
   - [`collapse`](#collapse)
   - [`pathing`](#pathing)
   - [`hearing`](#hearing)
3. [Gameplay Mechanics & Narrative](#gameplay-mechanics--narrative)
   - [`interact`](#interact)
   - [`rope`](#rope)
   - [`bridge`](#bridge)
   - [`chains`](#chains)
   - [`zipline`](#zipline)
   - [`combat`](#combat)
   - [`hazards`](#hazards)
   - [`cutscene`](#cutscene)
   - [`curve`](#curve)
4. [Input, Local Co-op & Online Multiplayer](#input-local-co-op--online-multiplayer)
   - [`input`](#input)
   - [`coop`](#coop)
   - [`net`](#net)
5. [Camera, VFX, Shaders & UI](#camera-vfx-shaders--ui)
   - [`camera`](#camera)
   - [`layers`](#layers)
   - [`parallax`](#parallax)
   - [`force_field`](#force_field)
   - [`sway`](#sway)
   - [`particles`](#particles)
   - [`air`](#air)
   - [`rain`](#rain)
   - [`weather`](#weather)
   - [`distortion`](#distortion)
   - [`heat_haze`](#heat_haze)
   - [`grade`](#grade)
   - [`glow`](#glow)
   - [`health_bar`](#health_bar)
6. [Assets, Audio, Persistence & Tooling](#assets-audio-persistence--tooling)
   - [`assets`](#assets)
   - [`remote_assets`](#remote_assets)
   - [`sound`](#sound)
   - [`footsteps`](#footsteps)
   - [`saves`](#saves)
   - [`json`](#json)
   - [`hot_reload`](#hot_reload)
   - [`window`](#window)
   - [`capture`](#capture)
   - [`editor`](#editor)

---

## Core Plugin & System Sets

**Module:** `platformer_core` (`src/lib.rs`)

Add `PlatformerCorePlugin` once during app startup. It initializes shared resources (`TileMapDirty`, `CameraRig`, `CameraShake`, `DistortionWaves`, `Wind`, `PngAssetCache`, `PhysicsConfig`, `PhysicsClock`, `MovingPlatforms`, `EntitySpriteRegistry`, `Inventory`, `PendingSceneActions`, `CutsceneLibrary`, `CutsceneDirector`, `CutsceneInput`, `HotReloadWatcher`, `Hearing`), registers core Bevy messages (`ReloadEvent`, `PickupEvent`, `DoorLockedEvent`, `PlayCutsceneEvent`, `CutsceneFinishedEvent`, `SceneActionEvent`, `DropLanded`, `Shock`, `PlaySound`), and configures the `CoreSystemSet` schedule:

```text
CoreSystemSet::HotReload
  -> CoreSystemSet::Input      (your game writes MoveInput / CutsceneInput here)
  -> CoreSystemSet::Interact   (paused while a cutscene is active)
  -> CoreSystemSet::Cutscene
  -> CoreSystemSet::Physics    (60 Hz simulation + ropes + sway + particles; paused in cutscenes)
  -> CoreSystemSet::Camera     (smooth/room camera, followed by distortion & sound)
```

`PlatformerCorePlugin` does not require render or audio plugins, so the same setup works in headless tests.

---

## World, Maps & Physics

### `tilemap`

Editor-independent map representation with Y-up pixel coordinates where `(0, 0)` is the bottom-left corner of the map and cell `(col, row)` counts upward and rightward from `(0, 0)`.

- **Key types:**
  - `TileKind`: `Empty`, `Solid`, `OneWay`, `Ladder`, `Hazard`.
  - `TileMap`: grid of `TileKind` with `tile_size`, queries (`get`, `set`, `is_solid`, `solid_at`, `is_one_way`, `is_ladder`, `is_hazard`, `world_to_cell`, `cell_bounds`, `world_size`).
  - `WorldMap`: complete parsed map holding `tilemap: TileMap`, visual `TileLayer`s, `TilesetRef`s, `RoomBounds`, `EntitySpawn`s, and `TriggerZone`s.
  - `TileMapDirty` & `MapTileVisual`: synchronizes tile damage/destruction back to spawned sprite entities.
  - `raycast` & `is_clear`: fast DDA grid raycasting returning `RayEnd` / `TileHit`.
- **Usage:**

```rust
use bevy::prelude::*;
use platformer_core::tilemap::{TileKind, TileMap, is_clear, raycast};

let mut map = TileMap::new(32, 16, 16.0);
for col in 0..32 {
    map.set(col, 0, TileKind::Solid);
}

let visible = is_clear(&map, Vec2::new(24.0, 24.0), Vec2::new(160.0, 24.0));
let hit = raycast(&map, Vec2::new(24.0, 64.0), Vec2::NEG_Y, 128.0);
```

### `autotile`

8-neighbor (`256-mask`) and 4-neighbor autotiling bitmasks and 3×3 neighborhood iteration for tile grids.

- **Key constants & helpers:** `BIT_N`, `BIT_S`, `BIT_W`, `BIT_E`, `BIT_NW`, `BIT_SW`, `BIT_NE`, `BIT_SE`, `CARDINAL_MASK`, `CORNER_MASK`, `FULL_MASK`, `NEIGHBORS_8`, `surrounds_mask(x, y, matches)`, `cardinal_fallback(mask)`, `open_sides(mask)`, `neighborhood_3x3(x, y, width, height)`.
- **Usage:** Call `surrounds_mask` to select autotile sprites from a 256-mask tileset (falling back to `cardinal_fallback(mask)` for sparse sets) and iterate `neighborhood_3x3` to refresh only adjacent tiles when a block is carved or placed.

### `ldtk`

LDtk v1.5.3 (`.ldtk`) single-world project loader producing a `WorldMap`.

- **Key types:** `LdtkMapping`, `load_ldtk(path, &mapping)`, `parse_ldtk_str(json, base_dir, &mapping)`.
- **Usage:** Configure `LdtkMapping` with your collision layer name, integer-grid values for `Solid`/`OneWay`/`Ladder`/`Hazard`, entity layer names, and optional camera room fields, then call `load_ldtk` and spawn visuals via `tilemap::spawn_tilemap_visuals`.

### `tiled`

Tiled JSON (`.tmj`, `.json`) finite orthogonal map loader supporting embedded and external JSON tilesets.

- **Key types:** `TiledMapping`, `load_tiled(path, &mapping)`, `parse_tiled_str(json, base_dir, &mapping)`.
- **Usage:** Map Tiled layer/tile class names into `TiledMapping`, call `load_tiled`, insert the resulting `WorldMap` as a resource, and call `tilemap::spawn_tilemap_visuals` + `interact::spawn_world_entities`.

### `physics`

Deterministic 60 Hz swept-AABB tile physics anchored at the bottom-center of each body's feet. Swept collision resolution prevents tunneling at any velocity.

- **Key types:**
  - `PhysicsConfig` (resource) and `PhysicsConfigOverride` (per-entity override): gravity, run speed, jump velocity, coyote time, jump buffer, ledge climb timings, roll speed/duration, fall-roll threshold.
  - `PhysicsClock`: fixed-timestep accumulator; pair with `Motion` (`Motion::at(pos)` + `motion.follow(pos, &clock, dt)`) for smooth render interpolation at arbitrary display refresh rates.
  - `PlatformerBody`: position, velocity, half-extents, grounded/crouching/rolling/climbing/ledge states (`LedgeState`).
  - `MoveInput`: per-entity directional, jump, crouch, roll, climb, and interact inputs written in `CoreSystemSet::Input`.
  - `MovingPlatform` & `MovingPlatforms`: dynamic solid/one-way decks that carry standing bodies.
  - `step_body`, `move_against_tiles`, `damage_tile`: standalone helpers usable inside custom game systems.
- **Usage:**

```rust
use bevy::prelude::*;
use platformer_core::physics::{Motion, MoveInput, PlatformerBody};

fn spawn_player(mut commands: Commands) {
    let start = Vec2::new(64.0, 32.0);
    commands.spawn((
        PlatformerBody {
            pos: start,
            half: Vec2::new(6.0, 14.0),
            ..default()
        },
        MoveInput::default(),
        Motion::at(start),
        Transform::from_translation(start.extend(10.0)),
    ));
}
```

### `destruct`

Destructible 2D pixel-and-tile worlds that punch irregular blast holes simultaneously through a `TileMap` and up to 3 layered RGBA scene textures, respecting indestructible steel masks, collapsing detached pixel islands, spawning bouncing pixel chips, and compactly RLE-serializing destruction state.

- **Key types:**
  - `DestructConfig`, `BlastShape`, `Blast` (`Blast::from_hit`, `break_cells`, `contains`, `is_edge`).
  - `Steel`: indestructible mask queried via `holds(point)`.
  - `Decks`: floor regions preserved or broken alongside tiles.
  - `Pictures` & `Scene`: holds the 3 RGBA art layers and punches holes via `Pictures::tear(...)`, returning `Torn` (broken chips, freed islands, updated pixels).
- **Usage:** Build `Pictures` from your level's foreground/midground/edge images, create a `Blast::from_hit(...)` on explosion impact, call `blast.break_cells(&mut tilemap, &steel)` to update physics collision, and call `pictures.tear(...)` to carve pixels and spawn falling debris chips.

### `fire`

Tile-based block fire propagation, burn timers, and cardinal/radial ignition raycasting.

- **Key types & helpers:** `FireGrid`, `BlockFire` (`tick(dt, &cfg)`, `bursts_past(burn_point)`), `FireConfig`, `FireTick`, `FireCell`, `ray_first_block`, `cardinal_blocks_beside`, `radial_ray_blocks`.
- **Usage:** Store `FireGrid` alongside your terrain grid, call `light_initial` / `apply_burn` / `apply_force_burn` when blocks ignite, and advance each active cell with `BlockFire::tick` to emit ground blazes, flame puffs, and neighbor spread.

### `collapse`

Delayed tile-collapse propagation queues and shaking loose-block timers.

- **Key types & helpers:** `BrokenBlock`, `CollapseFollows`, `step_shaking_timers(&mut shaking, dt)`, `drain_ready_broken(&mut broken, dt)`.
- **Usage:** Queue newly destroyed cells into `Vec<BrokenBlock>`, drain ready entries with `drain_ready_broken`, and tick shaking slabs/roofs with `step_shaking_timers` before spawning falling block entities.

### `pathing`

2D platformer grid A* pathfinding and real-time steering (`PathAgent`) for AI units.

- **Key types:**
  - `PathGrid`: trait implemented by `TileMap` (and any custom grid) describing solid/ladder/walkable cells.
  - `Skills`: `Skills::walker(jump_height, max_drop)`, `Skills::wall_climber(jump_height)`, `Skills::ceiling_climber(jump_height, roof_cost)`.
  - `find_path(grid, from, to, skills) -> Option<Vec<Node>>`: computes a path across `Mode` transitions (walk, jump, drop, ladder, wall, ceiling).
  - `PathAgent`: call `agent.follow(path)` and then `let keys = agent.steer(grid, &place, dt)` each tick to translate waypoints into movement/jump `Keys`.
- **Usage:**

```rust
use platformer_core::pathing::{PathAgent, Place, Skills, find_path};
use platformer_core::tilemap::TileMap;

fn steer_enemy(map: &TileMap, agent: &mut PathAgent, place: &Place, target: (i32, i32), dt: f32) {
    if !agent.has_way() {
        let start = place.cell_on(map);
        agent.follow(find_path(map, start, target, Skills::walker(3, 5)));
    }
    let keys = agent.steer(map, place, dt);
    // Feed keys.side(), keys.jump, keys.climb into your AI's MoveInput
    let _ = keys;
}
```

### `hearing`

Stealth and suspicious AI sound-reaction state machine (`Doubts` / `Doubt`) for enemies reacting to gunshots, explosions, or footsteps.

- **Key types & helpers:**
  - `Doubt`: queued action (`Wait(f32)`, `Ask`, `Face(f32)`, `Look`, `Go(Cell)`).
  - `Doubts`: constructors (`pausing`, `of_enemy`, `of_hunter`, `turning`, `watching`, `in_hiding`) plus `follow`, `step(dt)`, `arrive`, `think`, `turns`, `goes`, `is_over`.
  - `side_of(sound_x, x)`, `is_behind(sound, feet, facing)`, `turns_round(&mut thoughts, roll)`, `looks_for(seed)`.
- **Usage:** Store `Doubts` on suspicious enemies, call `doubts.step(dt)` each tick to drive question-mark bubbles, facing flips, sight checks, and `PathAgent` movement toward `Doubt::Go(cell)`, and call `doubts.arrive()` once the unit reaches the cell.

---

## Gameplay Mechanics & Narrative

### `interact`

Map-driven entities and level interactions wired automatically into `CoreSystemSet::Interact`.

- **Key types:**
  - `PickupItem` + `Inventory` + `PickupEvent`: collectible items stored by string ID.
  - `Interactable` (`InteractableKind`: switches, doors, teleporters) + `DoorLockedEvent`: key-gated doors and interactive props.
  - `Elevator` (`ElevatorMode`) + `ElevatorDeck`: moving vertical/horizontal platforms whose deck stamps into `TileMap` when stopped so bodies can climb onto it.
  - `TriggerVolume` + `SceneActionEvent` + `PendingSceneActions`: enter/exit/stay volumes dispatching `SceneAction`s (camera switches, cutscenes, door toggles, custom events).
  - `EntitySpriteRegistry` (`EntitySpriteSpec`): maps entity kind/sub-key strings from LDtk/Tiled into sprite assets.
  - `spawn_world_entities`: instantiates all entities from a loaded `WorldMap`.
  - `PreservedWorldState`: snapshots elevator/entity state across hot reloads.
- **Usage:** Register sprites in `EntitySpriteRegistry`, call `spawn_world_entities` after loading a map, and read `MessageReader<PickupEvent>`, `MessageReader<DoorLockedEvent>`, or `MessageReader<SceneActionEvent>` in your game systems.

### `rope`

Verlet-integrated rope chains simulated in lockstep with `CoreSystemSet::Physics` so climbing bodies never desync from the rope.

- **Key types:**
  - `Rope`: created with `Rope::new(...)` and optional `.landing(indices)`. Supports `settle` / `settle_on`, `cut(|a, b| ...)` (returns cut positions), `unpin(|p| ...)`, and `break_again` for save restoration.
  - `Point` & `Link`: inspect vertex positions (`pos`, `between(alpha)` for render interpolation) and cut/pinned states.
  - `RopeClimber`: attach to a `PlatformerBody` entity to allow grabbing, climbing, swinging, and sliding along `Rope` entities.
- **Usage:** Spawn an entity with a `Rope` component (plus your renderer reading `rope.points()` / `rope.links()`). `PlatformerCorePlugin` automatically runs `swing_ropes` after `step_fixed_simulation`.

### `bridge`

Rope-supported wooden/suspension bridges built on top of `Rope` and `TileMap`.

- **Key types:** `Bridge`, `Deck`, `DEFAULT_SPAN`, `DEFAULT_OVERHANG`.
- **Usage:** Attach `Bridge` to the same entity as a `Rope` whose deck points start pinned, and call `bridge.update(&mut rope, &mut tilemap, keep_fn)` whenever ropes or posts are cut. Unsupported spans automatically lose their pins and solid floor cells and collapse under rope physics.

### `chains`

Vertical hanging chains with damped bounce physics and cascading top-to-bottom link collapse.

- **Key types & helpers:**
  - `Bouncy`: damped spring vertical bounce + step-on strain counter (`trigger() -> Option<u32>`, `lift(dt) -> f32`, `steps()`).
  - `ChainLink`, `ChainLinkState`, `pick_weak_link(len, seed)`, `chain_link_y(base_y, lift, index, count)`, `step_chain_collapse(&mut links, dt, delay)`.
- **Usage:** Track hanging links in `Vec<ChainLinkState>`, call `bouncy.trigger()` when a body steps on the hanging platform, apply `chain_link_y` using `bouncy.lift(dt)`, and despawn entities returned by `step_chain_collapse` when links snap.

### `zipline`

Zipline cable physics: catching a cable from above, sliding under gravity, hand-over-hand climbing, dynamic sag/bending, and detach velocity impulses.

- **Key types & helpers:** `ZiplineCable` (`between`, `way`, `length`, `is_level`, `part`, `catches`, `bend_points`), `ZiplineRider` (`attach`, `is_back`, `climbs`, `height`, `step`, `detach_impulse`), `ZiplineDetach`, `cable_y_at`.
- **Usage:** Check `cable.catches(feet, vel, dt)` while airborne to construct a `ZiplineRider`, advance it every frame with `rider.step(move_x, fire_held, feet.y, dt)`, and apply `rider.detach_impulse(...)` on jump or cable end.

### `combat`

2D combat primitives: rounded-box / circle `Shell` colliders, swept projectile sampling, segment distance, stepped raycasting, and multi-phase telegraphed laser beams.

- **Key types & helpers:** `Shell` (`circle`, `rounded_box`, `touches`), `swept_samples`, `first_shell_hit`, `point_to_segment_dist`, `raycast_stepped`, `LaserPhase`, `BeamConfig`, `BeamState` (`new`, `step`, `visual_width`, `flicker`, `end_point`, `aim_at`), `BeamTick`.
- **Usage:** Use `first_shell_hit` to sweep fast shots against entity/doodad `Shell`s without tunneling, and drive boss or hazard laser beams with `BeamState::step` + `point_to_segment_dist`.

### `hazards`

Reusable 2D platformer trap and hazard helpers for proximity land mines and rolling hazards.

- **Key types & helpers:** `MineOutcome`, `step_mine_fuse`, `is_feet_over_mine`, `find_mine_candidates`, `advance_roll_frame`, `apply_vertical_bounce`.
- **Usage:** Drive buried land mines with `step_mine_fuse` and `is_feet_over_mine`, place minefields with `find_mine_candidates`, and animate/bounce rolling boulders with `advance_roll_frame` and `apply_vertical_bounce`.

### `cutscene`

Data-driven, letterboxed cutscenes loaded from `.cutscene.json` files.

- **Key types:**
  - `CutsceneLibrary`: load scripts via `load_file(path)`.
  - `PlayCutsceneEvent` & `CutsceneFinishedEvent`: trigger playback and react when finished.
  - `CutsceneDirector`: active playback state (`director.is_active()`). While active, `PlatformerCorePlugin` pauses gameplay interactions and physics and silences level audio.
  - `CutsceneInput`: advance dialogue or skip cutscene (written in `CoreSystemSet::Input`).
  - Layer types: `CutsceneDef`, `CutsceneLayer`, `FilmFrame`, `VectorFrame`, `VectorPolygon`, `DialogueLine`, `SfxCue`.
- **Usage:** Load `.cutscene.json` files into `ResMut<CutsceneLibrary>`, then send `PlayCutsceneEvent` with the cutscene ID via `MessageWriter<PlayCutsceneEvent>`.

### `curve`

Keyframe animation curve sampling for UI transitions, camera paths, weapon recoil, or cutscene channels.

- **Key types:** `Easing` (`Linear`, `EaseIn`, `EaseOut`, `EaseInOut`, `Step`), `Keyframe`, `sample_curve(&[(t, v)], t)`, `sample_eased_curve(&[Keyframe], t)`.
- **Usage:**

```rust
use platformer_core::curve::{Easing, Keyframe, sample_eased_curve};

let keys = [
    Keyframe { time: 0.0, value: 0.0, easing: Easing::EaseOut },
    Keyframe { time: 1.0, value: 100.0, easing: Easing::Linear },
];
let y = sample_eased_curve(&keys, 0.5);
```

---

## Input, Local Co-op & Online Multiplayer

### `input`

Rebindable keyboard controls, deadzone-filtered gamepad sampling, and 1–4 player local input slot routing.

- **Key types:**
  - `KeyMap<const N: usize>`: fixed-size binding table with swap-on-conflict `rebind(slot, key)`, `pressed_with_alts`, `just_pressed_with_alts`, and JSON persistence (`write_to_json`, `read_from_json`).
  - `BINDABLE_KEYS`, `key_to_storage`, `key_from_storage`, `key_display_label`, `first_bindable_just_pressed`.
  - `GamepadSample` & `sample_gamepad(pad, STICK_DEADZONE)`: normalized directional axes and button states (`ButtonState`).
  - `InputDevice` & `LocalInputSlots`: maps up to `MAX_LOCAL_PLAYERS` (4) players to keyboard halves or specific connected gamepads.
- **Usage:** Store `KeyMap<N>` and `LocalInputSlots` as Bevy resources; sample each active slot in `CoreSystemSet::Input` to populate each player's `MoveInput`.

### `coop`

Reusable 2–4 player local co-op building blocks.

- **Key types:**
  - `PlayerSlot(u8)` (`P1`..`P4`, `index()`, `label()`) and `DEFAULT_COOP_COLORS`.
  - `CoopRoster` (resource) & `SlotState`: tracks joined players, lives (`join`, `leave`, `lives`, `add_lives`), and FIFO `death_order` for teammate rescue/revival.
  - `coop_camera_extents` & `coop_camera_focus`: computes the bounding box and clamped focus point covering all alive players.
  - `CoopLeashConfig`, `OffscreenAction`, `step_offscreen_leash`: ticks per-player offscreen timers and tells the game when to teleport a lagging teammate back to the leader.
  - `CornerAnchor` & `corner_for_slot(slot)`: returns `(corner, inward_sign)` for 4-corner HUD placement (P1 bottom-left, P2 bottom-right, P3 top-left, P4 top-right).
- **Usage:** Insert `CoopRoster::with_players(count, lives)`, tag each player entity with `PlayerSlot`, drive camera targeting with `coop_camera_focus`, and check `step_offscreen_leash` every frame.

### `net`

Listen-server multiplayer primitives modeled on a Host + up to 3 Clients architecture over non-blocking UDP, with zero external transport dependencies (optional `rustls` when `feature = "net_tls"` is enabled for `wss://`).

#### Submodules

| Submodule | Key Types & Functions | Role |
| :--- | :--- | :--- |
| `net::transport` | `UdpNetPeer`, `NetEvent`, `DEFAULT_GAME_PORT` (`7777`), `DEFAULT_DISCOVERY_PORT` (`47777`) | Non-blocking UDP socket with `host()`, `connect()`, `lan_browser()`, reliable (ACK + retransmit + MTU chunking) and unreliable channels, `session_id` filtering across level transitions, ping keepalive, LAN broadcast beacons, and unicast probe targets (`set_probe_targets`). |
| `net::wire` | `WireWriter`, `WireReader`, `PacketFrame`, `Channel`, `rle_encode`, `rle_decode`, `MAX_CHUNK_PAYLOAD` (`1150`) | Compact little-endian binary codec, RLE compression for tile deltas/snapshots, and MTU-safe framing (`WIRE_MAGIC = b"PCN\x01"`). |
| `net::lobby` | `NetRole`, `PeerId`, `RoomAnnouncement`, `NetLobbyState`, `NetLobbySlot`, `NetChatLog`, `NetChatEntry` | 4-slot lobby roster encoding/decoding, LAN/Tailscale room beacons, and fading in-game chat log. |
| `net::predict` | `InputHistory<I>`, `InputRecord<I>`, `reconcile_position`, `decay_visual_offset` | Client-side input recording (`seq: u32`) and deterministic server reconciliation with smooth visual error decay. |
| `net::interp` | `InterpBuffer<T>`, `NetLerp`, `PingTracker` | Timestamped interpolation buffer for smooth remote entity playback and per-peer RTT/timeout tracking. |
| `net::tailscale` | `TailscaleInfo`, `TailscalePeer`, `encode_room_code`, `decode_room_code`, `resolve_connect_addr`, `copy_to_clipboard`, `paste_from_clipboard` | Native Tailscale discovery (`tailscale status --json`), Crockford Base32 + CRC-8 room codes (`XXXX-XXXX-XXXX`), MagicDNS/IP/room-code address resolution, and cross-platform OS clipboard helpers. |
| `net::ws_bridge` | `WsHostBridge`, `WsClientBridge`, `start_tailscale_funnel`, `stop_tailscale_funnel`, `parse_ws_url`, `is_ws_url`, `DEFAULT_WS_BRIDGE_PORT` (`7778`) | Transparent RFC 6455 WebSocket (`ws://` / `wss://`) <-> local UDP bridge so friends without Tailscale can join a host published via Tailscale Funnel. `start_tailscale_funnel` enforces a 4-second timeout and copies activation URLs to the clipboard if Funnel is not yet enabled; call it from a background thread to avoid blocking UI frames. |
| `net::relay` | `UdpRelayServer`, `relay_create_packet`, `relay_join_packet`, `relay_data_packet`, `parse_relay_code_reply` | Optional standalone single-port VPS UDP relay allocating 4-character Crockford Base32 room codes and forwarding datagrams without port forwarding. |

- **Minimal Host / Client loop:**

```rust
use platformer_core::net::{DEFAULT_DISCOVERY_PORT, DEFAULT_GAME_PORT, NetEvent, UdpNetPeer};

// Host
let mut host = UdpNetPeer::host(DEFAULT_GAME_PORT, DEFAULT_DISCOVERY_PORT, "Host")?;
// Client (supports IP:port, Tailscale MagicDNS, or Crockford room code via resolve_connect_addr)
let addr = platformer_core::net::resolve_connect_addr("127.0.0.1:7777", DEFAULT_GAME_PORT)?;
let mut client = UdpNetPeer::connect(addr, "Player2")?;

// Inside your Bevy Update system:
for event in host.poll(now_secs) {
    match event {
        NetEvent::PeerConnected { peer, name } => { /* assign lobby slot */ }
        NetEvent::Message { from, payload, reliable } => { /* decode with WireReader */ }
        NetEvent::PeerDisconnected { peer } => { /* free slot */ }
        _ => {}
    }
}
```

---

## Camera, VFX, Shaders & UI

### `camera`

2D platformer camera controller supporting smooth follow, room-snap with transitions, viewport sizing, and trauma screen shake.

- **Key types:** `CameraRig` (resource), `CameraMode` (follow vs room-snap), `CameraTarget` (component on tracked entity), `CameraShake` (resource: `add(amount)`, `step(dt)`), `RoomTransition`, `resolve_viewport_size`, `find_room_for_point`.
- **Usage:** Attach `CameraTarget` to the player (or a virtual focus entity for co-op), configure `ResMut<CameraRig>`, and trigger screen shake via `shake.add(0.6)`. `PlatformerCorePlugin` runs `update_platformer_camera` in `CoreSystemSet::Camera`.

### `layers`

Multi-camera 2D render-layer sorting splitting `Sprite`, `Mesh2d`, and `Text2d` entities across `Backdrop`, `World`, `Front`, and `Overlay` cameras by Z depth.

- **Plugin:** `LayersPlugin::new(LayerDepths { world, front, overlay })`.
- **Key types & helpers:** `Layer` (`at`, `mask`, `camera`), `LayerDepths`, `WorldCamera`, `OverlayCamera`, `OffStage`, `spawn_layer_cameras(commands, front, projection, target)`.
- **Usage:** Add `LayersPlugin::new(depths)`, spawn the `Backdrop`/`World`/`Overlay` child cameras with `spawn_layer_cameras`, and attach world color-grading to `WorldCamera` so HUD/overlays on `OverlayCamera` remain crisp.

### `parallax`

Camera-following 2D parallax layers with wind drift, piecewise depth interpolation, and deterministic scatter RNG.

- **Key types & helpers:** `ParallaxCamera`, `ParallaxXOffset`, `ParallaxLayer` (`sprite_position(camera, offset_x)`), `update_parallax_layers`, `interpolate_depth(anchors, depth)`, `Lcg`, `hash_unit`.
- **Usage:** Tag your primary camera with `ParallaxCamera`, init `ParallaxXOffset`, attach `ParallaxLayer` to backdrop sprites, and schedule `update_parallax_layers` after camera movement.

### `force_field`

Embedded WGSL animated fresnel energy force-field shader (`force_field.wgsl`) with bump distortion, pattern scrolling, opacity fade, and hit-flash tint.

- **Plugin:** `ForceFieldRenderPlugin`.
- **Key types & helpers:** `ForceFieldMaterial` (`new`, `set_look(age, tiling, opacity, hit_flash)`), `raw_repeating_image`, `decode_uv2_mesh`.
- **Usage:** Add `ForceFieldRenderPlugin`, build a `ForceFieldMaterial` from repeating pattern/bump/mask/fresnel textures, and call `material.set_look(...)` each frame.

### `sway`

Spring-damped bending for leaves, grass, moss, and hanging rope tips pushed by global wind, passing `PlatformerBody` entities, and expanding `Shock` fronts.

- **Plugin (optional GPU shader):** `SwayRenderPlugin` + `SwayMaterial` (`SwayMode`, `pack_occluded_sheet`).
- **Key types:** `Wind` (resource), `Sway` (component: `Sway::new(area, reach, rate)`, `aside()`, `speed()`), `Shock` (message for blast impulses), `Fronts`, `sway_offset`.
- **Usage:** Spawn foliage with `Sway::new(bounds, reach, rate)`. Either bend sprites manually using `sway.aside()` or render them with `MeshMaterial2d(materials.add(SwayMaterial::new(...)))` and update `mat.set_aside(sway.aside())`. Send `Shock` messages on explosions to ripple nearby foliage.

### `particles`

Physics-driven debris, bleeding torn parts, and liquid droplets that bounce off `TileMap` surfaces, emit `DropLanded` events, stain tiles (`Stain`), and drip from wet ceilings (`Drip`).

- **Key types:** `Liquid` (configure viscosity/color/gravity; `Liquid::drop`, `Liquid::burst`), `LiquidDrop`, `Debris`, `Bleeding`, `DropLanded`, `Stain`, `Drip`, `Side`, `Dice` (deterministic RNG), `spread_points`, `hanging_tips`.
- **Usage:** Spawn bursts with `liquid.burst(...)` or debris with `Debris` + `Bleeding`. `PlatformerCorePlugin` advances all particles automatically in `CoreSystemSet::Physics` and caps active drops at `MAX_DROPS` (`1500`).

### `air`

Ambient atmospheric particles around the camera: camera-wrapping dust/pollen `Mote`s and tumbling `Drifter`s (leaves, ash, petals) shed from entities marked with `AirShedder`.

- **Plugin:** `AirPlugin`.
- **Key types:** `AirConfig` (resource), `AirArt`, `AirShedder`, `AirBurst`, `Mote`, `Drifter`, `build_quad_frames`, `quad_pixels`, `fill_air`.
- **Usage:** Add `AirPlugin`, insert `AirConfig` and `AirArt` (e.g. built with `build_quad_frames`), call `fill_air` when entering a biome, and tag swaying foliage with `AirShedder`.

### `rain`

Layered 2D rain rendered as velocity-stretched, vertex-colored meshes that fade over their lifetime and collide with solid `TileMap` roofs and floors.

- **Key types:** `RainVeil` (static layer descriptor: speed, angle, density, colors), `RainShower` (`RainShower::new(&VEIL)`, `step_on_tilemap`, `step_with`, `mesh()`), `sync_rain_showers`.
- **Usage:** Spawn one or more `RainShower` entities with `Mesh2d` and `ColorMaterial`, and schedule `sync_rain_showers` (or call `step_on_tilemap` + update the mesh asset) each frame.

### `weather`

Generic weather transition primitives linking rain, color grading, bloom, lightning storms, and slow-motion effects.

- **Key types & helpers:** `Shift<T>` (`still`, `at`), `ScreenFlash<T>` (`new`, `step`), `LightningStorm` (`step`, `is_lit`), `TimeSlowBlend` (`step`), `move_toward`, `step_glow`, `hot_flash_strength`.
- **Usage:** Drive smooth sky/rain transitions with `Shift`, trigger explosion or lightning flashes with `ScreenFlash`, advance thunderstorm cadence with `LightningStorm::step(dt)`, and smoothly slew `Glow` parameters via `step_glow`.

### `distortion`

Fullscreen radial space-warp shockwave post-process shader (`distortion.wgsl`) for muzzle blasts, explosions, or portals (up to `MAX_DISTORTION_WAVES = 4` simultaneous rings). Automatically skips fullscreen cutscenes.

- **Plugin:** `DistortionRenderPlugin`.
- **Key types:** `DistortionWaves` (resource: `spawn_shockwave`, `spawn_shockwave_scaled`, `spawn_blast`, `spawn_pinch`, `push`, `clear`), `DistortionWave`, `DistortionUniform`.
- **Usage:** Add `DistortionRenderPlugin` (the uniform update system is already registered by `PlatformerCorePlugin`) and call `waves.spawn_blast(world_pos)` whenever an explosion occurs.

### `heat_haze`

Fullscreen shimmering heat-haze distortion pass (`heat_haze.wgsl`) above fires, vents, or lava pools (up to `MAX_HAZE_SLOTS = 8` emitters).

- **Plugin:** `HeatHazeRenderPlugin`.
- **Key types:** `HeatHazeNoise(Handle<Image>)` (tiling normal/noise texture resource), `Haze` (world-space emitter: `Haze::new(x, y, strength, even_to)`), `HeatHaze` (camera component built via `build_heat_haze`).
- **Usage:** Add `HeatHazeRenderPlugin`, insert `HeatHazeNoise`, and update your active 2D camera's `HeatHaze` component each frame with `build_heat_haze(...)`.

### `grade`

Fullscreen 3D-LUT color grading and lighting-tint post-process pass (`grade.wgsl`) supporting smooth crossfades between two LUT strips.

- **Plugin:** `GradeRenderPlugin`.
- **Key types:** `GradeTables(Handle<Image>)` (vertical strip of LUTs), `Grade` (camera component: `Grade::of_layer(from, to, blend, light)`, `Grade::of_picture(to, blend)`), `GradePass`.
- **Usage:** Add `GradeRenderPlugin`, insert `GradeTables`, and attach `Grade` to your 2D camera to tint or grade biomes and scenes.

### `glow`

Multi-pass sRGB 2D bloom/glow and optional card vignette post-process pass (`glow.wgsl`).

- **Plugin:** `GlowRenderPlugin`.
- **Key types:** `Glow` (camera component configuring threshold/intensity/radius), `CardLook(u32)` (optional vignette/card mask component).
- **Usage:** Add `GlowRenderPlugin` and attach `Glow` (and optionally `CardLook`) to any 2D camera.

### `health_bar`

Arcade-style boss health gauge with an instant fill bar, a delayed trailing damage bar, and an automatic post-death hide timer.

- **Key types:** `HealthBar`, `HealthBarStyle`, `HealthGauge`, `spawn_health_bar(commands, parent, style)`.
- **Usage:** Call `spawn_health_bar` under your HUD root, then call `bar.step(hp / max_hp, dt)` each frame and read `bar.fill_width()`, `bar.trail_width()`, and `bar.is_finished(share)` to size/hide the bar sprites.

---

## Assets, Audio, Persistence & Tooling

### `assets`

Synchronous PNG asset loading with stable hot-reloadable Bevy handles, sprite-sheet frame math, CPU RGBA pixel canvases, and bitmap font rendering.

- **Key types:**
  - `PngAssetCache`: `load_png(path, &mut images)` returns a `CachedImage` whose handle stays valid across `reload_png`.
  - `SpriteSheet`: `frame_rect(col, row)` and `frame_rect_index(idx)`.
  - `Canvas` & `Pixel` (`[u8; 4]`): offscreen pixel buffer (`new`, `from_image`, `row`, `row_mut`, `lay`, `into_image`) plus `rgba_image` / `image_pixels`.
  - `BitmapFont`: `BitmapFont::from_grid(...)` for pixel-perfect text blitting onto a `Canvas`.

### `remote_assets`

*Requires Cargo feature `remote_assets` (enabled by default).*

Portable asset directory discovery and on-demand HTTPS pack downloader for private S3 / Cloudflare R2 / HTTPS servers. Keeps game binaries lightweight while letting players supply their own pack server URL and optional bearer/auth token; packs are SHA-256 verified, unpacked safely into the OS user cache, and reused offline.

- **Plugin:** `AssetBootstrapPlugin::new(spec).on_ready(|dir| ...)`
- **Key types:**
  - `AssetSpec`: defines app name, pack env var, local fallback directory, required marker files, and cache path (`resolve_dir`, `cache_dir`, `load_source`).
  - `AssetState` (`Bevy` `States`) & `assets_ready` run condition: gates gameplay startup until local or downloaded assets exist.
  - `AssetRoot(PathBuf)`: resource populated with the resolved asset directory once ready.
  - `AssetManifest`, `PackEntry`, `AssetSource`, `SyncProgress`, `sync_packs`, `unpack_tar_gz`.
- **Usage:**

```rust
use bevy::prelude::*;
use platformer_core::remote_assets::{AssetBootstrapPlugin, AssetSpec, AssetState, assets_ready};

App::new()
    .add_plugins(DefaultPlugins)
    .add_plugins(AssetBootstrapPlugin::new(my_asset_spec()))
    .add_systems(OnEnter(AssetState::Ready), load_game_assets)
    .add_systems(Update, run_game.run_if(assets_ready));
```

### `sound`

Distance-attenuated spatial 2D audio, looping ambient hums, PCM WAV validation, and smooth background music track fading.

- **Key types:**
  - `Hearing` (resource): listener ear position and attenuation falloff.
  - `PlaySound` (message): one-shot clips deduplicated per clip so crowds do not stack into clipping noise.
  - `Hum` (component): looping positional sound source that fades by distance from the camera.
  - `load_wav(path)` & `validate_pcm_wav(bytes)`: loads and validates uncompressed PCM `.wav` files into Bevy `AudioSource`.
  - `MusicFade`, `replace_music_track<M>`, `set_music_volume<M>`: crossfade and switch background music entities tagged with marker component `M`.
- **Usage:** `PlatformerCorePlugin` runs `play_sounds`, `hum`, and `hold_sounds` after `CoreSystemSet::Camera`. Pause Bevy `Time` to hold active level sounds; active cutscenes automatically silence them.

### `footsteps`

Surface-aware footstep and character voice primitives.

- **Key types & helpers:** `SurfaceKind` (`Dirt`, `Stone`, `Metal`, `Wood`, `Grass`, `Slime`), `TreadMove` (`Step`, `Rung`, `Bump`, `Jump`, `WallJump`, `Stab`, `Climb`, `LeaveLadder`, `Land`, `Flip`, `Roll`, `Push`), `VoiceCooldowns`, `is_soon`, `probe_first_surface`, `probe_wall_beside`, `probe_ceiling_above`.
- **Usage:** Map your game's tile IDs into `SurfaceKind`, probe walls/ceilings via `probe_wall_beside` / `probe_ceiling_above`, and gate rapid voice effort clips with `VoiceCooldowns` + `is_soon`.

### `saves`

Atomic JSON save files stored in platform-appropriate user directories (macOS `Application Support`, Linux `XDG_DATA_HOME`, Windows `APPDATA`).

- **Key types:** `SaveFile` (`SaveFile::of_user(game, name)`, `SaveFile::new(path)`, `exists()`, `read()`, `write(&JsonValue)`, `set_aside(reason)`).
- **Guarantees:** Writes go to a temporary file and atomically rename over the target only after completion. If an existing save fails to parse, `set_aside` moves it to a timestamped backup instead of deleting player progress.

### `json`

Strict, zero-dependency RFC 8259 JSON parser and serializer used by `ldtk`, `tiled`, `cutscene`, `saves`, `input`, `remote_assets`, and `net::tailscale`.

- **Key types:** `JsonValue`, `JsonNumber`, `JsonError`, `parse_json(input)`, `JsonValue::object([...])`.

### `hot_reload`

Live file watcher (FNV-1a content fingerprints) that reloads modified maps, cutscenes, and PNG images while the game is running. Broken or half-written files are rejected atomically without corrupting the live world.

- **Key types:** `HotReloadWatcher` (`watch_map`, `watch_cutscene`, `watch_image`, `unwatch_map`, `clear`, `poll_now`), `MapLoaderConfig`, `ReloadEvent`, `WatchKind`, `LiveWorld`.
- **Usage:** Register files with `ResMut<HotReloadWatcher>`; `PlatformerCorePlugin` polls them in `CoreSystemSet::HotReload` and emits `ReloadEvent` whenever an asset updates.

### `window`

Window lifecycle helpers shared across Bevy 2D platformers.

- **Plugin:** `WindowControlsPlugin` (`WindowControlsPlugin::default()` or `WindowControlsPlugin::maximized()`).
- **Key types & helpers:**
  - `initial_window_mode(fullscreen_env, disable_env)` & `parse_fullscreen_flag`: enables borderless fullscreen via an environment variable unless overridden (e.g. during headless screenshot captures).
  - `toggle_fullscreen`: runtime toggle via `F11`, `Alt+Enter`, or `Cmd+F`.
  - `maximize_window`: startup maximization system.

### `capture`

Headless offscreen frame capture driven by scripted key sequences for deterministic visual regression testing.

- **Key types:** `Capture` (`Capture::from_env(prefix, key_map)`, `install(app)`, `create_target(size, &mut images)`), `Step`, `parse_steps`.
- **Environment variables:**
  - `<PREFIX>_CAPTURE`: output directory for PNG frames.
  - `<PREFIX>_KEYS`: space-separated scripted inputs such as `"R60 RJ20 .30"` (hold right 60 frames, right+jump 20 frames, wait 30 frames).
  - `<PREFIX>_EVERY`: save every *N*th frame.
  - `<PREFIX>_RATE`: fixed capture frame rate (default `60` Hz).

### `editor`

Reusable 2D level editor tools, bounded Undo/Redo snapshots, grid brush helpers, and deterministic procedural level-generation RNG.

- **Key types & helpers:** `EditorTool` (`Terrain`, `Backwall`, `Doodad`, `Spawn`), `TileBrush`, `DoodadBrush`, `GridHistory<T>` (`push`, `undo`, `redo`, `can_undo`, `can_redo`, `clear`), `paint_rect_u8`, `flood_fill_u8`, `world_to_editor_cell`, `cycle_index`, `ProcgenRng`.
- **Usage:** Store `GridHistory<LevelDraft>` alongside your editor state to add Undo/Redo (`push` before mutating), use `paint_rect_u8` / `flood_fill_u8` for fast terrain brushes, and seed reproducible procedural levels with `ProcgenRng::new(seed)`.
