//! Multi-camera 2D render-layer sorting (`Backdrop` / `World` / `Front` / `Overlay`).
//!
//! Splits a 2D scene into four ordered cameras that share the same projection and
//! render target so post-processing effects (e.g. color grading on [`WorldCamera`],
//! bloom on the front camera) never bleed into HUD or cutscene overlays.
//!
//! Add [`LayersPlugin`] with your depth thresholds [`LayerDepths`] and call
//! [`spawn_layer_cameras`] around your primary `Front` camera.

use bevy::camera::visibility::{RenderLayers, VisibilitySystems};
use bevy::camera::{CameraOutputMode, RenderTarget};
use bevy::prelude::*;
use bevy::transform::TransformSystems;

/// World-space Z thresholds that partition sprites, meshes, and 2D text across
/// the four [`Layer`] bands.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct LayerDepths {
    /// Entities with `z < world` render on [`Layer::Backdrop`].
    pub world: f32,
    /// Entities with `world <= z < front` render on [`Layer::World`].
    pub front: f32,
    /// Entities with `front <= z < overlay` render on [`Layer::Front`];
    /// entities with `z >= overlay` render on [`Layer::Overlay`].
    pub overlay: f32,
}

impl Default for LayerDepths {
    fn default() -> Self {
        Self {
            world: -260.0,
            front: -85.5,
            overlay: 500.0,
        }
    }
}

/// The four ordered 2D render layers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Layer {
    /// Default layer (`0`): entities without an explicit [`RenderLayers`] belong here.
    World,
    /// Sky and distant parallax behind the gameplay world.
    Backdrop,
    /// Projectiles, particles, and foreground effects.
    Front,
    /// HUD, menus, and cutscene overlays unaffected by world post-FX.
    Overlay,
}

impl Layer {
    /// Classifies a world-space `z` coordinate using `depths`.
    pub fn at(z: f32, depths: LayerDepths) -> Self {
        match z {
            z if z < depths.world => Self::Backdrop,
            z if z < depths.front => Self::World,
            z if z < depths.overlay => Self::Front,
            _ => Self::Overlay,
        }
    }

    /// Bevy [`RenderLayers`] bitmask for this layer.
    pub fn mask(self) -> RenderLayers {
        RenderLayers::layer(self as usize)
    }

    /// Pre-configured Bevy [`Camera`] for this layer. Only [`Layer::Overlay`]
    /// flushes the finished frame to the target; earlier passes skip output.
    pub fn camera(self) -> Camera {
        let order = match self {
            Self::Backdrop => 0,
            Self::World => 1,
            Self::Front => 2,
            Self::Overlay => 3,
        };
        Camera {
            order,
            clear_color: match self {
                Self::Backdrop => ClearColorConfig::Default,
                _ => ClearColorConfig::None,
            },
            output_mode: match self {
                Self::Overlay => CameraOutputMode::default(),
                _ => CameraOutputMode::Skip,
            },
            ..default()
        }
    }
}

/// Marker for the [`Layer::World`] camera (attach color grading / weather effects here).
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct WorldCamera;

/// Marker for the [`Layer::Overlay`] camera (HUD and cutscene cards).
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct OverlayCamera;

/// Opts an entity out of automatic [`LayersPlugin`] assignment (useful for
/// separate sub-scenes such as 3D world maps with their own cameras and layers).
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct OffStage;

/// Spawns the [`Layer::Backdrop`], [`Layer::World`] ([`WorldCamera`]), and
/// [`Layer::Overlay`] ([`OverlayCamera`]) child cameras under the `front` camera.
pub fn spawn_layer_cameras(
    commands: &mut Commands,
    front: Entity,
    projection: &Projection,
    target: Option<&RenderTarget>,
) -> (Entity, Entity, Entity) {
    let mut spawn = |layer: Layer| {
        let look = (Camera2d, layer.camera(), layer.mask(), Msaa::Off);
        let mut camera = commands.spawn((look, projection.clone(), ChildOf(front)));
        if let Some(target) = target {
            camera.insert(target.clone());
        }
        camera.id()
    };
    let backdrop = spawn(Layer::Backdrop);
    let world = spawn(Layer::World);
    let overlay = spawn(Layer::Overlay);
    commands.entity(world).insert(WorldCamera);
    commands.entity(overlay).insert(OverlayCamera);
    (backdrop, world, overlay)
}

/// Automatically assigns [`RenderLayers`] to every `Sprite`, `Mesh2d`, and
/// `Text2d` (except [`OffStage`]) whenever its [`GlobalTransform`] changes.
#[derive(Default)]
pub struct LayersPlugin {
    pub depths: LayerDepths,
}

impl LayersPlugin {
    pub const fn new(depths: LayerDepths) -> Self {
        Self { depths }
    }
}

impl Plugin for LayersPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(self.depths).add_systems(
            PostUpdate,
            sort_into_layers
                .after(TransformSystems::Propagate)
                .before(VisibilitySystems::CheckVisibility),
        );
    }
}

#[allow(clippy::type_complexity)]
fn sort_into_layers(
    mut commands: Commands,
    depths: Res<LayerDepths>,
    drawn: Query<
        (Entity, &GlobalTransform, Option<&RenderLayers>),
        (
            Or<(With<Sprite>, With<Mesh2d>, With<Text2d>)>,
            Changed<GlobalTransform>,
            Without<OffStage>,
        ),
    >,
) {
    for (entity, place, current) in &drawn {
        let mask = Layer::at(place.translation().z, *depths).mask();
        if *current.unwrap_or(&Layer::World.mask()) != mask {
            commands.entity(entity).try_insert(mask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_route_to_the_layer_of_their_z_and_follow_z_changes() {
        let depths = LayerDepths {
            world: -260.0,
            front: -85.5,
            overlay: 500.0,
        };
        let mut app = App::new();
        app.add_plugins((TransformPlugin, LayersPlugin::new(depths)));

        let mut spawn = |z: f32| {
            app.world_mut()
                .spawn((Sprite::default(), Transform::from_xyz(0.0, 0.0, z)))
                .id()
        };
        let cases = [
            (-420.0, Layer::Backdrop),
            (-265.0, Layer::Backdrop),
            (-255.0, Layer::World),
            (-100.0, Layer::World),
            (-85.5, Layer::Front),
            (10.0, Layer::Front),
            (500.0, Layer::Overlay),
        ];
        let entities: Vec<_> = cases.iter().map(|&(z, _)| spawn(z)).collect();
        let off_stage = app
            .world_mut()
            .spawn((
                Sprite::default(),
                Transform::from_xyz(0.0, 0.0, -420.0),
                OffStage,
            ))
            .id();

        app.update();

        let mask_of = |app: &App, entity: Entity| {
            app.world()
                .get::<RenderLayers>(entity)
                .cloned()
                .unwrap_or_default()
        };
        for (&entity, &(z, layer)) in entities.iter().zip(&cases) {
            assert_eq!(mask_of(&app, entity), layer.mask(), "z {z}");
        }
        assert_eq!(mask_of(&app, off_stage), RenderLayers::default());

        // Moving an entity across a threshold updates its RenderLayers automatically.
        let moved = entities[0];
        app.world_mut()
            .get_mut::<Transform>(moved)
            .unwrap()
            .translation
            .z = -120.0;
        app.update();
        assert_eq!(mask_of(&app, moved), Layer::World.mask());
    }
}
