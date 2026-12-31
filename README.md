# platformer-core

A Bevy `0.20.1` library for 2D platformers. It holds only what does not depend on a particular game: no game assets, formats or rules.

- LDtk and Tiled map loaders, PNG tilesets, sprite sheets, RGBA pixel canvases and bitmap fonts;
- deterministic 60 Hz tile physics with frame-rate interpolation (`Motion`), tile/AABB raycasting, ledge grab and climb-up, ladders, one-way and moving decks, climbable stopped elevator decks (`ElevatorDeck`), crouch, and roll by key or at the end of a long fall;
- destructible 2D pixel-and-tile worlds (`destruct`): uneven holes punched in both the `TileMap` and RGBA scene layers, indestructible steel masks, detached island collapse, bouncing pixel chips and RLE save/load;
- debris, torn parts, hanging-tip detection and drops of a liquid that bounce, splash, wet the tiles and drip from wet ceilings;
- atmospheric air particles (`air`): camera-wrapping dust/pollen motes and tumbling drifters shed from swaying foliage;
- leaves and grass that sway in the wind, when a body goes through them and after a shock, plus an optional GPU bend/turn shader (`SwayMaterial`, `SwayRenderPlugin`) with static occlusion masks;
- ropes and rope-supported bridges (`bridge::Bridge`) that hang from their pins, swing, can be cut by segments, break unsupported spans and carry a body that climbs, swings itself and slides down a slope;
- smooth-follow and room-snap cameras;
- headless offscreen frame capture with scripted key playback (`capture`);
- pickups, switches, locked doors, elevators, teleporters and triggers;
- data-driven cutscenes of pictures, polygons, films, dialogue and sound;
- sounds of the level that get quieter with the distance: a clip sounds once at a time or hums on at its place, background music fade/track switching (`MusicFade`, `replace_music_track`, `set_music_volume`), and a film silences them. A pause of the game time holds them;
- portable asset directory discovery and on-demand HTTPS pack downloader (`remote_assets`): lets a lightweight binary download SHA-256-verified `.tar.gz` asset packs from the player's own private S3 / Cloudflare R2 / HTTPS server into the user cache, with an embedded Bevy setup & progress UI and offline reuse;
- a save file of the player: a new one replaces the old one only when it is complete, and a broken one is set aside;
- multi-slot rebindable input (`input`): swap-on-conflict keyboard maps with JSON serialization, deadzone-filtered gamepad sampling, and 1–4 player local slot routing;
- layered 2D mesh rain (`rain`): velocity-stretched fading rain streaks with tile-floor/roof collisions;
- 2D platformer grid A* pathfinding and waypoint steering (`pathing`): walking, jumping, ledge drops, ladders, wall climbing, and ceiling crawling over `TileMap` or any `PathGrid`;
- 2D post-processing stack with embedded WGSL shaders: radial space-warp shockwaves (`distortion`), shimmering heat haze (`heat_haze`), 3D-LUT color grading (`grade`), and multi-pass sRGB bloom/vignette (`glow`);
- arcade boss health bar (`health_bar`) with a delayed trailing damage bar and post-death hide timer;
- window lifecycle controls (`window`): env-driven initial borderless fullscreen, runtime `F11` / `Alt+Enter` / `Cmd+F` toggle, and startup maximization;
- hot reload of maps, cutscenes and images.

## Use

Games depend on a version tag, so a change here reaches a game only when the game moves to a new tag:

```toml
platformer-core = { git = "<url of this repository>", tag = "v0.14.0" }
```

To try local changes in a game before a new tag, add this to its `Cargo.toml` and do not commit it:

```toml
[patch."<the same url>"]
platformer-core = { path = "<path to this repository>" }
```

## Checks

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```
