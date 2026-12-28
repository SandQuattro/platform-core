//! The same small hall drawn in LDtk and in Tiled loads as the same world.

use std::path::Path;

use bevy::prelude::*;
use platformer_core::ldtk::{LdtkMapping, parse_ldtk_str};
use platformer_core::tiled::{TiledMapping, parse_tiled_str};
use platformer_core::tilemap::{RoomBounds, SceneAction, TileKind};

/// 4 by 3 cells of 16 px: a ledge on the left over a solid floor.
const LDTK: &str = r#"{
    "jsonVersion": "1.5.3", "externalLevels": false, "worlds": [],
    "worldLayout": "Free", "defaultGridSize": 16,
    "defs": {
        "layers": [
            {"uid": 1, "identifier": "Entities", "__type": "Entities"},
            {"uid": 2, "identifier": "Foreground", "__type": "Tiles"},
            {"uid": 3, "identifier": "Collision", "__type": "IntGrid", "intGridValues": [
                {"value": 1, "identifier": "solid"}, {"value": 2, "identifier": "one_way"}]}
        ],
        "tilesets": [{"uid": 10, "identifier": "terrain", "relPath": "terrain.png",
            "pxWid": 32, "pxHei": 16, "tileGridSize": 16, "spacing": 0, "padding": 0,
            "__cWid": 2, "__cHei": 1}]
    },
    "levels": [{
        "identifier": "Hall", "worldX": 0, "worldY": 0, "pxWid": 64, "pxHei": 48,
        "layerInstances": [
            {"layerDefUid": 1, "__type": "Entities", "__gridSize": 16, "__opacity": 1,
             "visible": true, "__pxTotalOffsetX": 0, "__pxTotalOffsetY": 0,
             "intGridCsv": [], "autoLayerTiles": [], "gridTiles": [],
             "entityInstances": [
                {"__identifier": "Door", "iid": "a", "__pivot": [0.5, 1], "px": [56, 32],
                 "width": 16, "height": 32, "fieldInstances": [
                    {"__identifier": "id", "__type": "String", "__value": "door"},
                    {"__identifier": "key", "__type": "String", "__value": "card"}]},
                {"__identifier": "Trigger", "iid": "b", "__pivot": [0, 0], "px": [16, 0],
                 "width": 16, "height": 32, "fieldInstances": [
                    {"__identifier": "id", "__type": "String", "__value": "alarm"},
                    {"__identifier": "actions", "__type": "Array<String>",
                     "__value": ["open_door:door"]}]}]},
            {"layerDefUid": 2, "__type": "Tiles", "__gridSize": 16, "__opacity": 1,
             "visible": true, "__pxTotalOffsetX": 0, "__pxTotalOffsetY": 0,
             "__tilesetDefUid": 10, "intGridCsv": [], "autoLayerTiles": [],
             "entityInstances": [], "gridTiles": [
                {"px": [0, 16], "src": [16, 0], "f": 0},
                {"px": [0, 32], "src": [0, 0], "f": 0}, {"px": [16, 32], "src": [0, 0], "f": 1},
                {"px": [32, 32], "src": [0, 0], "f": 0}, {"px": [48, 32], "src": [0, 0], "f": 1}]},
            {"layerDefUid": 3, "__type": "IntGrid", "__gridSize": 16, "__opacity": 1,
             "visible": true, "__pxTotalOffsetX": 0, "__pxTotalOffsetY": 0,
             "__cWid": 4, "__cHei": 3, "intGridCsv": [0, 0, 0, 0, 2, 0, 0, 0, 1, 1, 1, 1],
             "autoLayerTiles": [], "gridTiles": [], "entityInstances": []}
        ]
    }]
}"#;

/// 2147483649 is tile 1 flipped horizontally.
const TILED: &str = r#"{
    "orientation": "orthogonal", "infinite": false, "width": 4, "height": 3,
    "tilewidth": 16, "tileheight": 16,
    "tilesets": [{"firstgid": 1, "name": "terrain", "tilewidth": 16, "tileheight": 16,
        "columns": 2, "tilecount": 2, "image": "terrain.png",
        "imagewidth": 32, "imageheight": 16,
        "tiles": [{"id": 0, "type": "solid"}, {"id": 1, "type": "one_way"}]}],
    "layers": [
        {"type": "tilelayer", "name": "Collision",
         "data": [0, 0, 0, 0, 2, 0, 0, 0, 1, 1, 1, 1]},
        {"type": "tilelayer", "name": "Foreground",
         "data": [0, 0, 0, 0, 2, 0, 0, 0, 1, 2147483649, 1, 2147483649]},
        {"type": "objectgroup", "name": "Objects", "objects": [
            {"id": 1, "name": "Hall", "type": "Room", "x": 0, "y": 0, "width": 64, "height": 48},
            {"id": 2, "name": "", "type": "Door", "x": 48, "y": 0, "width": 16, "height": 32,
             "properties": [{"name": "id", "type": "string", "value": "door"},
                            {"name": "key", "type": "string", "value": "card"}]},
            {"id": 3, "name": "", "type": "Trigger", "x": 16, "y": 0, "width": 16, "height": 32,
             "properties": [{"name": "id", "type": "string", "value": "alarm"},
                            {"name": "actions", "type": "string", "value": "open_door:door"}]}]}
    ]
}"#;

#[test]
fn a_map_is_the_same_world_in_ldtk_and_tiled() {
    let dir = Path::new("maps");
    let ldtk = parse_ldtk_str(LDTK, dir, &LdtkMapping::default()).expect("LDtk map");
    let tiled = parse_tiled_str(TILED, dir, &TiledMapping::default()).expect("Tiled map");

    // Guards against two worlds that agree because both are empty.
    let (empty, solid, ledge) = (TileKind::Empty, TileKind::Solid, TileKind::OneWay);
    assert_eq!(
        ldtk.tilemap.cells,
        [
            [solid; 4],
            [ledge, empty, empty, empty],
            [empty, empty, empty, empty]
        ]
        .concat()
    );
    assert_eq!(
        ldtk.rooms,
        [RoomBounds {
            id: "Hall".into(),
            min: Vec2::ZERO,
            max: Vec2::new(64.0, 48.0),
        }]
    );
    assert_eq!(ldtk.layers[0].tiles.len(), 5);
    assert_eq!(ldtk.entities[0].id, "door");
    assert_eq!(
        ldtk.triggers[0].actions,
        [SceneAction::OpenDoor("door".into())]
    );

    assert_eq!(ldtk.tile_size, tiled.tile_size);
    assert_eq!(ldtk.tilemap, tiled.tilemap);
    assert_eq!(ldtk.rooms, tiled.rooms);
    assert_eq!(ldtk.tilesets, tiled.tilesets);
    assert_eq!(ldtk.layers, tiled.layers);
    assert_eq!(ldtk.entities, tiled.entities);
    assert_eq!(ldtk.triggers, tiled.triggers);
}
