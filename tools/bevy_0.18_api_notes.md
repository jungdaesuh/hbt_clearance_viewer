# Bevy 0.18 API notes (verified against docs.rs, 2026-06-01)

Verified facts for the port's later waves, to avoid coding against churned (pre-0.18)
APIs. Source: docs.rs/bevy/latest (0.18.1). Re-verify if bumping versions.

## Spawning / components (no bundles since 0.15)
- `commands.spawn((Camera3d::default(), Transform::from_xyz(..).looking_at(t, Vec3::Y)))`
- Mesh: `(Mesh3d(mesh_handle), MeshMaterial3d(mat_handle), Transform, Visibility)`
- Lights are components: `DirectionalLight { illuminance, shadows_enabled, ..default() }`,
  `PointLight { .. }`. `AmbientLight` — verify resource-vs-component in 0.18.
- `ClearColor(Color::srgb_u8(0x0b,0x0e,0x14))` resource. `Color::srgb_u8(r,g,b)` for sRGB hex.

## glTF / GLB
- `asset_server.load(GltfAssetLabel::Scene(0).from_asset("file.glb"))` → spawn `SceneRoot(handle)`.
- Or load `Handle<Gltf>`, poll `Res<Assets<Gltf>>` → `gltf.scenes[0]`, `gltf.named_scenes["x"]`,
  `gltf.named_meshes: HashMap<Box<str>, Handle<GltfMesh>>`; `Assets<GltfMesh>` →
  `GltfMesh.primitives[].mesh: Handle<Mesh>`.
- To recolor a loaded scene by node name: spawn `SceneRoot`, observe `SceneInstanceReady`,
  walk descendants querying `Name` + `Mesh3d`, insert `MeshMaterial3d`. (Our GLB has NO
  materials and identity node transforms — verified — so the named_meshes path also works.)

## Events: the 0.17/0.18 split (IMPORTANT)
- **Buffered pub/sub events → `Message` + `MessageReader<T>` / `MessageWriter<T>`** (the old
  `Event`/`EventReader` rename). `FileDragAndDrop` is read via `MessageReader<FileDragAndDrop>`.
- **Observer-targeted events → `Event` + `.observe(|e: On<E>| ..)`** (e.g. `On<Pointer<Over>>`).
- So a custom buffered signal like `CoilsChanged` should be `#[derive(Message)]` + `MessageReader`,
  NOT `EventReader`. Picking/UI callbacks use observers (`On<...>`).

## FileDragAndDrop (Phase 7)
```rust
fn on_drop(mut reader: MessageReader<FileDragAndDrop>) {
    for e in reader.read() {
        if let FileDragAndDrop::DroppedFile { window, path_buf } = e { /* read path_buf */ }
    }
}
```
Variants: `DroppedFile{window,path_buf}`, `HoveredFile{window,path_buf}`, `HoveredFileCanceled{window}`.
Native only carries bytes; web drag-drop needs `web-sys` glue (Phase 8).

## ExtendedMaterial / cutaway (Phase 4)
```rust
#[derive(Asset, AsBindGroup, TypePath, Clone)]
struct ClipExt { #[uniform(100)] plane: Vec4 /* xyz=normal, w=const; +enable */ }
impl MaterialExtension for ClipExt { fn fragment_shader() -> ShaderRef { "shaders/clip.wgsl".into() } }
// register: MaterialPlugin::<ExtendedMaterial<StandardMaterial, ClipExt>>::default()
// use: MeshMaterial3d(ext_materials.add(ExtendedMaterial{ base: StandardMaterial{..}, extension: ClipExt{..} }))
```
- `ExtendedMaterial<B,E>{ base, extension }`; `AsBindGroup` auto-impl'd. Extension uniform binding
  indices must not clash with StandardMaterial's (use a high index like 100).
- WGSL: import the PBR fragment, compute `dot(world_pos.xyz, plane.xyz)+plane.w`, `discard` on cull side.

## Picking (Phase 6)
- `MeshPickingPlugin` is NOT in DefaultPlugins — add it explicitly (verify exact name/path in 0.18).
- `Pickable { should_block_lower, is_hoverable }` (+ `Pickable::IGNORE`); entities hoverable by default.
- `entity.observe(|e: On<Pointer<Over>>| ..)` / `Out` / `Click`. `On<Pointer<Click>>` has `.entity`,
  `.propagate(false)`.
- **`Pointer<E>.entity` is RE-TARGETED during bubbling** (verified against bevy_ecs-0.18.1
  `PropagateEntityTrigger::trigger` — `event.set_event_target(current_entity)` before each ancestor
  hop, trigger.rs:313; `Pointer` is `#[entity_event(propagate = PointerTraversal, auto_propagate)]`).
  So an observer on a parent node that looks itself up via `event.entity` (the `HoverFill` and
  inspector-row pattern) sees ITS OWN entity when the hit child's event bubbles to it — never the
  child. Global observers fire at every hop, so they must tolerate seeing ancestor entities.

## Panel scrolling + UI-over gate (Nav/UX Phase 5, verified against bevy_ui/bevy_picking-0.18.1 src 2026-06-11)
- **`ScrollPosition(pub Vec2)`** (`bevy::ui::ScrollPosition`, NOT in the prelude) is the scroll
  offset of an `overflow: scroll_*` node, in logical px, top-left origin. A scrollable `Node` does
  NOTHING without this component present; nothing writes it automatically from the wheel — you route
  `AccumulatedMouseScroll` to it yourself. Clamp to `[0, content - viewport]` via `ComputedNode`:
  `content_size()`, `size()`, `inverse_scale_factor()` (physical px → logical). See the canonical
  `bevy/examples/ui/scroll.rs`.
- **`AccumulatedMouseScroll`** (`bevy::input::mouse`) is a per-frame resource (reset each frame),
  `{ unit: MouseScrollUnit::{Line,Pixel}, delta: Vec2 }`. Both a `PreUpdate` camera system and an
  `Update` UI system can read it the same frame (it's a `Res`, not consumed like an event).
- **UI-over-pointer detection**: `HoverMap` (`bevy::picking::hover::HoverMap`, a `Res`) maps
  `PointerId → {Entity: HitData}`. The pointer is "over UI" iff any hovered entity for
  `PointerId::Mouse` has a `ComputedNode`. A panel `Node` WITHOUT a `Pickable` component is hoverable
  AND blocks lower picks (so the panel background registers, not just its widgets); `Pickable::IGNORE`
  panels delegate to their interactive children. This is the SSOT both panel-scroll and the camera
  gate read.
- **Scroll-vs-zoom mutual exclusion** is the single `PointerOverUi(bool)` resource (set in `ui.rs`
  from `HoverMap` in `PreUpdate` after `PickingSystems::Last`): `scroll_panels` only scrolls while
  it's true; `camera.rs`'s `gate_camera_over_ui` sets `EditorCam.enabled_motion = EnabledMotion{pan,
  orbit,zoom}` (all false while over UI). `EnabledMotion` has NO `PartialEq` (derives only Debug/
  Clone/Reflect) — compare a field for the change guard. The crate's `pan/orbit/zoom` methods
  early-return when the flag is false, so a stray `Zoom` Start message becomes a no-op.

## bevy_ui (Phase 3)
```rust
commands.spawn((
    Button,
    Node { width: px(200), height: px(65), border: UiRect::all(px(5)),
           justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
    BorderColor::all(Color::BLACK), BackgroundColor(col), BorderRadius::all(px(8)),
    children![( Text::new("label"), TextFont { font_size: 13.0, ..default() }, TextColor(col) )],
)).observe(|c: On<Pointer<Click>>, ..| { c.propagate(false); });
```
- Base UI component is `Node` (flexbox/grid). `Val` via `px(..)`, `percent(..)`. `Interaction`
  component for hover/press state; `RelativeCursorPosition` for cursor-in-node.

## Web (Phase 8)
- `webgl2` is a DEFAULT bevy feature (no action); `webgpu` opt-in. Target `wasm32-unknown-unknown`,
  Trunk. `console_error_panic_hook`.

## bevy_editor_cam 0.8 — camera controller (Nav/UX Phase 1, verified against crate src 2026-06-11)
- Resolves cleanly against bevy 0.18.1 (depends on individual `bevy_*` 0.18.1 subcrates). `bevy_framepace`
  is only a dev-dependency of the crate's own example — NOT pulled into our build.
- Register: `DefaultEditorCamPlugins` (plugin group) + a `bevy_picking` backend (we already add
  `MeshPickingPlugin`). Put `EditorCam { .. }` on the `Camera3d` entity — it is the controller + settings.
- **UI gating is via picking, not a flag.** Panels spawned with `Pickable::IGNORE` stop the camera from
  *anchoring on* UI, but a drag that *begins over* a panel still starts a scene motion. To fully block
  motion over UI, set `editor_cam.enabled_motion = EnabledMotion{pan:false,orbit:false,zoom:false}` while
  the pointer is over a UI node (checked at every `start_*`). (Phase 5 scroll-routing will add this gate.)
- **Input remap (LMB-orbit parity).** The crate's `default_camera_inputs` hardcodes RMB-orbit/LMB-pan as
  locals (not configurable). We `DefaultEditorCamPlugins.build().disable::<DefaultInputPlugin>()` and add our
  own `viewer_camera_inputs` that writes `EditorCamInputMessage::{Start{kind:MotionKind::*},End}`; the crate's
  public `EditorCamInputMessage::receive_messages` / `send_pointer_inputs` still do the anchor + zoom math.
  Must re-register `add_message::<EditorCamInputMessage>()` + `init_resource::<CameraPointerMap>()` and keep
  the `PreUpdate` chain `.after(PickingSystems::Last).before(EditorCam::update_camera_positions)`.
- **Wheel zoom is unit-aware already** (`MouseScrollUnit::Line ×150`, `Pixel ×1` in `send_pointer_inputs`);
  macOS trackpad two-finger scroll arrives as `Pixel` and zooms. A true pinch-magnify gesture is NOT handled
  (crate `// TODO: add pinch zoom support`).
- **No az/el/r, no "set orbit" API.** Reset/Focus/Spin are done by writing the camera `Transform` while
  `editor_cam.current_motion == CurrentMotion::Stationary` (the crate supports moving the camera between
  user motions). After a teleport: set `editor_cam.last_anchor_depth = -(eye-target).length()` and
  `current_motion = Stationary`. Auto-spin = `transform.rotate_around(pivot, Quat::from_rotation_y(yaw))`
  each frame, guarded on `Stationary` so user input wins. `CurrentMotion` lives at
  `bevy_editor_cam::controller::motion::CurrentMotion` (not in the prelude).
- Gotchas: the controller rewrites `Projection::Perspective.near` every frame (far is left alone); the child
  point light is parented so it keeps following the eye; `Camera3d::default()` already brings the `Camera`
  required-components the input query needs.

## Shadows + GizmoConfig (Nav/UX Phase 4, verified against bevy_gizmos-0.18.1 src 2026-06-11)
- **DirectionalLight shadows**: `DirectionalLight { shadows_enabled: true, .. }` casts shadows under WebGL2.
  We enable shadows on the KEY light only (fill + camera-child point light stay off) and drop
  `GlobalAmbientLight.brightness` so the contact shadow reads. KNOWN LIMIT: the cutaway clip is a forward-
  fragment `discard` (`materials.rs`), NOT a prepass override, so clipped geometry still casts its full
  un-clipped shadow. Documented + accepted (no prepass clip variant — stretch/out of scope).
- **Gizmo line width default is `2.0` px**, NOT 1 px (`GizmoLineConfig::default().width == 2.0`,
  `bevy_gizmos-0.18.1/src/config.rs:234`). The plan's "(inferred 1 px)" was wrong.
- **Configure gizmos at startup** via `ResMut<GizmoConfigStore>`:
  `let (cfg, _) = store.config_mut::<DefaultGizmoConfigGroup>(); cfg.line.width = 2.5;`. `GizmoConfig` fields:
  `enabled: bool`, `line: GizmoLineConfig { width, perspective, style, joints }`, `depth_bias: f32`
  (range -1..=1; **-1 = always in front of geometry**, 0 = no change), `render_layers`.
- **Second gizmo group** (read-through-vessel layer): `#[derive(Default, Reflect, GizmoConfigGroup)] struct
  AidGizmos;`, register with `app.init_gizmo_group::<AidGizmos>()` (the `AppGizmoBuilder` trait, in the
  prelude), then draw with `Gizmos<AidGizmos>` (the `Gizmos<'w,'s, Config = DefaultGizmoConfigGroup>`
  generic). Give it `depth_bias < 0` so its lines render in front of the translucent vessel.
- **Gizmo primitives used**: `gizmos.circle(Isometry3d::new(center, rot), radius, color).resolution(n)`
  (default circle normal is local +Z — rotate local Z → world Y for an equatorial ring); `gizmos.axes(
  Transform, base_length)` (R/G/B arrows); `gizmos.line(a, b, color)`; `gizmos.rect(iso, size, color)`.
  Gizmos draw lines only (no filled polys) — a low-alpha radial fan stands in for a translucent quad.

## Fonts / default-font override (verified against bevy_text-0.18.1 src 2026-06-15)
- **The embedded default font is `FiraMono-subset.ttf`** (`bevy_text-0.18.1/src/lib.rs:73`,
  `DEFAULT_FONT_DATA`, behind the `default_font` feature) — basic-Latin only. Every UI symbol
  (`✓ ✕ △ ▸ ▾ ① × √ ≤` + Greek) renders as a tofu box with no custom font loaded.
- **`TextFont::default().font` is `Handle::<Font>::default()`** (`text.rs:312`), whose id is
  `AssetId::<Font>::default()`. `TextPlugin::build` inserts the embedded font at exactly that id
  (`lib.rs:101-106`: `assets.insert(AssetId::default(), Font::try_from_bytes(DEFAULT_FONT_DATA..))`).
- **Re-skin ALL default-font text in one place** by overwriting that id, in a plugin built AFTER
  `DefaultPlugins` (so `TextPlugin` already ran): `app.world_mut().resource_mut::<Assets<Font>>()
  .insert(AssetId::<Font>::default(), Font::try_from_bytes(include_bytes!("..ttf").to_vec())?)`.
  No per-`TextFont` `font:` handles needed. We bundle DejaVu Sans (Bitstream Vera / public-domain,
  `crates/app/assets/fonts/`) — `include_bytes!` embeds it (no async load / missing-asset race),
  and it covers the full glyph set used (verify with fonttools cmap vs the codepoints in `src/`).
