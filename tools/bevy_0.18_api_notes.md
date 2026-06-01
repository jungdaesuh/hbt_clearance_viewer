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
