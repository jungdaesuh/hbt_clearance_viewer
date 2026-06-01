//! HBT-EP banana-coil clearance viewer — Bevy app foundation.
//!
//! The Wave-2 skeleton: shared ECS types/resources ([`state`]), GLB load + per-group
//! machine render ([`scene`]), and the orbit camera ([`camera`]) are live; the
//! feature plugins ([`coils`], [`cutaway`], [`ui`], [`picking`], [`csv_load`]) are
//! registered stubs that Wave 3 fills in one file each. [`build_app`] assembles the
//! `App` so the binary and any headless harness share one wiring (SSOT).

pub mod camera;
pub mod coils;
pub mod csv_load;
pub mod cutaway;
pub mod picking;
pub mod scene;
pub mod state;
pub mod ui;

use bevy::light::GlobalAmbientLight;
use bevy::prelude::*;

use camera::CameraPlugin;
use coils::CoilsPlugin;
use csv_load::CsvPlugin;
use cutaway::CutawayPlugin;
use picking::PickingPlugin;
use scene::ScenePlugin;
use state::StatePlugin;
use ui::UiPlugin;

/// Window background, the HTML `scene.background` `0x0b0e14`.
const CLEAR_COLOR: Color = Color::srgb(
    0x0b as f32 / 255.0,
    0x0e as f32 / 255.0,
    0x14 as f32 / 255.0,
);

/// Assemble the viewer `App`: windowed `DefaultPlugins`, the dark clear colour,
/// the lighting rig, and every feature plugin (live + Wave-3 stubs). The
/// `HBT_SMOKE` env adds a headless boot check that exits after a few frames.
pub fn build_app() -> App {
    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: "HBT-EP — Banana Coil Clearance Viewer".to_string(),
            resolution: (1280u32, 800u32).into(),
            ..default()
        }),
        ..default()
    }))
    .insert_resource(ClearColor(CLEAR_COLOR))
    .add_systems(Startup, setup_lighting)
    .add_plugins((
        StatePlugin,
        ScenePlugin,
        CameraPlugin,
        CoilsPlugin,
        CutawayPlugin,
        UiPlugin,
        PickingPlugin,
        CsvPlugin,
    ));

    if std::env::var("HBT_SMOKE").is_ok() {
        app.add_systems(Update, smoke_exit);
    }
    app
}

/// The HTML lighting rig, in Bevy-appropriate (physically-based) magnitudes that
/// LOOK similar — colours map directly, numbers do not. Hemisphere fill is
/// approximated by a cool global ambient (Bevy has no `HemisphereLight`); a key +
/// fill `DirectionalLight` and the camera's child point light complete the rig.
fn setup_lighting(mut commands: Commands, mut ambient: ResMut<GlobalAmbientLight>) {
    // Cool ambient fill (HTML hemisphere sky #cfe0ff + low white ambient).
    ambient.color = Color::srgb_u8(0xcf, 0xe0, 0xff);
    ambient.brightness = 220.0;

    // Key light from (2.2, 3, 2.5) in the rendered Y-up frame — direction points
    // from that position toward the origin (HTML `d1` at intensity 0.85, white).
    commands.spawn((
        DirectionalLight {
            color: Color::WHITE,
            illuminance: 9_000.0,
            shadows_enabled: false,
            ..default()
        },
        Transform::from_xyz(2.2, 3.0, 2.5).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Fill light from (-3, -1.5, -2), cool tint #9fc1ff (HTML `d2` intensity 0.5).
    commands.spawn((
        DirectionalLight {
            color: Color::srgb_u8(0x9f, 0xc1, 0xff),
            illuminance: 5_000.0,
            shadows_enabled: false,
            ..default()
        },
        Transform::from_xyz(-3.0, -1.5, -2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

/// Exit after a few frames (HBT_SMOKE headless boot check). `AppExit` is a Bevy
/// 0.18 `Message`, so it is written through a `MessageWriter`.
fn smoke_exit(mut frames: Local<u32>, mut exit: MessageWriter<AppExit>) {
    *frames += 1;
    if *frames >= 8 {
        exit.write(AppExit::Success);
    }
}
