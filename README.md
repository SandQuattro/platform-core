# platformer-core

A Bevy `0.20.1` library for 2D platformers. It holds only what does not depend on a particular game: no game assets, formats or rules.

- LDtk and Tiled map loaders, PNG tilesets and sprite sheets;
- deterministic 60 Hz tile physics: ledge grab and climb-up, ladders, one-way and moving decks, crouch, and roll by key or at the end of a long fall;
- debris, torn parts and drops of a liquid that bounce, splash, wet the tiles and drip from wet ceilings;
- leaves and grass that sway in the wind, when a body goes through them and after a shock;
- ropes that hang from their pins, swing, can be cut, and carry a body that climbs, swings itself and slides down a slope, with chosen points that land on floors, for decks of bridges;
- smooth-follow and room-snap cameras;
- pickups, switches, locked doors, elevators, teleporters and triggers;
- data-driven cutscenes of pictures, polygons, films, dialogue and sound;
- sounds of the level that get quieter with the distance: a clip sounds once at a time or hums on at its place, and a film silences them. A pause of the game time holds them;
- a save file of the player: a new one replaces the old one only when it is complete, and a broken one is set aside;
- hot reload of maps, cutscenes and images.

## Use

Games depend on a version tag, so a change here reaches a game only when the game moves to a new tag:

```toml
platformer-core = { git = "<url of this repository>", tag = "v0.10.0" }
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
