//! Design-file drag-drop / file-dialog load + recompute.
//!
//! Ports the HTML viewer's two CSV ingest paths onto the Bevy spine and extends
//! them to viewer-owned Boozer render artifacts:
//!
//! 1. **Drag-drop** a `.csv` or viewer artifact `.json` onto the window
//!    (`FileDragAndDrop::DroppedFile`). Native only — on web Bevy's drag-drop
//!    event carries no file bytes, so the canvas drop path is deferred; the rfd
//!    button is the web load path.
//! 2. The UI's **"Load design" button** (or the `L` shortcut) opens an async
//!    [`rfd::AsyncFileDialog`], which returns the picked file's bytes. The async
//!    path keeps native Bevy frames responsive while a platform file panel is open
//!    and is required on web because the browser sandbox cannot read arbitrary
//!    filesystem paths.
//!
//! Both feed the shared [`load_design_text`] sink. CSV stays on the historical
//! path (`parse_coil_csv` → `Params::apply_meta` → swap `AppParams` + `Coils`);
//! JSON must be the stable viewer artifact parsed by
//! [`parse_boozer_render_artifact`]. Raw Simsopt `SIMSON`/`BoozerSurface` JSON is
//! rejected here and must be preconverted by the external Simsopt-side converter.
//!
//! **Cross-platform file acquisition** is the only thing that differs between
//! native and web, and it is the only target-cfg in the crate:
//! - Native (`#[cfg(not(target_arch = "wasm32"))]`): drag-drop reads the dropped
//!   `path_buf` directly; the button spawns a Bevy IO task that drives
//!   [`rfd::AsyncFileDialog`].
//! - Web (`#[cfg(target_arch = "wasm32")]`): the button spawns an async task
//!   (`wasm_bindgen_futures::spawn_local`) that drives [`rfd::AsyncFileDialog`].
//!   Both dialog paths send decoded design text back into the Bevy world over an
//!   `mpsc` channel; a polling system drains it and calls the *same*
//!   [`load_design_text`]. Acquisition diverges; the load pipeline does not.
//!
//! Design text and the on-disk file are external input, so every failure on that
//! boundary is surfaced loudly rather than swallowed: a bad drop, unreadable
//! file, raw Simsopt JSON, or invalid artifact leaves the current dataset
//! untouched and records why in [`DesignLoadStatus`].

use bevy::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use bevy::tasks::IoTaskPool;
use hbt_clearance_core::{
    parse_boozer_render_artifact, parse_coil_csv, BoozerRenderArtifact, CsvParseError,
};

use crate::coils::to_bevy_mesh;
use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    AppParams, Coils, CoilsChanged, DesignLoadSeverity, DesignLoadStatus, Group, GroupTag,
    LoadedDesignInfo, MachineRoot, PartLabel,
};

/// Installs design-file ingest: registers the [`OpenDesignDialogRequest`] message,
/// wires the file-dialog and (native) drag-drop systems, and the `L` shortcut.
///
/// File *acquisition* is the only target-divergent part: native registers the
/// async picker plus drag-drop; web registers the async picker. The shared
/// channel drain and [`load_design_text`] sink are registered the same on both.
pub struct CsvPlugin;

impl Plugin for CsvPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<OpenDesignDialogRequest>()
            .init_resource::<DynamicGeneratedCoils>()
            .init_resource::<DesignDialogState>()
            .insert_non_send_resource(LoadedDesignChannel::new())
            .add_systems(Update, request_dialog_on_shortcut);

        #[cfg(not(target_arch = "wasm32"))]
        app.add_systems(
            Update,
            (open_dialog, accept_dropped_files, drain_loaded_design),
        );

        #[cfg(target_arch = "wasm32")]
        app.add_systems(Update, (open_dialog, drain_loaded_design));
    }
}

/// Buffered request to open the "Load design" file dialog.
///
/// The UI plugin's "Load design" button writes this (and the `L` shortcut here
/// does too); [`open_dialog`] consumes it and opens the picker. Kept as a message
/// — rather than calling the dialog directly from the button — so the picker
/// lives in exactly one system and the UI stays decoupled from the file-IO layer
/// (SSOT for the load action).
#[derive(Message, Debug, Clone, Copy)]
pub struct OpenDesignDialogRequest;

#[derive(Resource, Debug, Clone, Default)]
struct DynamicGeneratedCoils {
    entities: Vec<Entity>,
}

#[derive(Resource, Debug, Clone, Copy, Default)]
struct DesignDialogState {
    open: bool,
}

#[derive(Debug)]
enum LoadedDesignResult {
    Loaded { source_name: String, text: String },
    Error(String),
    Dismissed,
}

struct LoadedDesignChannel {
    sender: std::sync::mpsc::Sender<LoadedDesignResult>,
    receiver: std::sync::mpsc::Receiver<LoadedDesignResult>,
}

impl LoadedDesignChannel {
    fn new() -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        Self { sender, receiver }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesignFileKind {
    Csv,
    RenderArtifactJson,
}

/// `L` opens the load dialog, mirroring the HTML viewer's keyboard shortcut.
/// `just_pressed` so the dialog opens once per key press, not every frame the
/// key is held.
fn request_dialog_on_shortcut(
    keys: Res<ButtonInput<KeyCode>>,
    mut requests: MessageWriter<OpenDesignDialogRequest>,
) {
    if keys.just_pressed(KeyCode::KeyL) {
        requests.write(OpenDesignDialogRequest);
    }
}

/// On an [`OpenDesignDialogRequest`] (native), open the async file picker and
/// send the chosen file's decoded text back through [`LoadedDesignChannel`].
/// Coalesces multiple requests into a single dialog so a burst of `L` presses or
/// button clicks cannot stack pickers.
#[cfg(not(target_arch = "wasm32"))]
fn open_dialog(
    mut requests: MessageReader<OpenDesignDialogRequest>,
    mut dialog_state: ResMut<DesignDialogState>,
    channel: bevy::ecs::system::NonSend<LoadedDesignChannel>,
) {
    if !start_dialog_if_requested(&mut requests, &mut dialog_state) {
        return;
    }

    let sender = channel.sender.clone();
    // rfd's native async dialog is created on the main thread, then awaited off-schedule.
    let picked_file = design_file_dialog().pick_file();
    IoTaskPool::get()
        .spawn(async move {
            let design_result = load_file_from_dialog(picked_file).await;
            send_loaded_design_result(&sender, design_result);
        })
        .detach();
}

#[cfg(not(target_arch = "wasm32"))]
async fn load_file_from_dialog(
    picked_file: impl std::future::Future<Output = Option<rfd::FileHandle>>,
) -> LoadedDesignResult {
    let Some(handle) = picked_file.await else {
        return LoadedDesignResult::Dismissed;
    };

    match std::fs::read_to_string(handle.path()) {
        Ok(text) => LoadedDesignResult::Loaded {
            source_name: source_name_for_path(handle.path()),
            text,
        },
        Err(err) => LoadedDesignResult::Error(format!(
            "could not read design file '{}': {err}",
            handle.path().display()
        )),
    }
}

/// Handle files dropped onto the window (native). Native `FileDragAndDrop`
/// carries the on-disk `path_buf`, so we read it directly. Hover/cancel variants
/// are ignored (no payload to load).
///
/// Web canvas drag-drop is deferred: Bevy's `FileDragAndDrop` event carries no
/// bytes on web, so a faithful web drop needs a `web-sys` `drop` listener that
/// reads the dropped `File` → `ArrayBuffer` and feeds bytes through the same
/// `LoadedDesignChannel`. Until then the rfd "Load design" button is the web load path.
#[cfg(not(target_arch = "wasm32"))]
fn accept_dropped_files(
    mut drops: MessageReader<FileDragAndDrop>,
    mut commands: Commands,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    root: Query<Entity, With<MachineRoot>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    mut generated: ResMut<DynamicGeneratedCoils>,
    mut loaded_design: ResMut<LoadedDesignInfo>,
    mut load_status: ResMut<DesignLoadStatus>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            match std::fs::read_to_string(path_buf) {
                Ok(text) => load_design_text(
                    &source_name_for_path(path_buf),
                    &text,
                    &mut commands,
                    &mut app_params,
                    &mut coils,
                    &root,
                    &mut meshes,
                    &mut materials,
                    &mut generated,
                    &mut loaded_design,
                    &mut load_status,
                    &mut coils_changed,
                ),
                Err(err) => reject_load(
                    &format!("could not read design file '{}': {err}", path_buf.display()),
                    &mut load_status,
                ),
            }
        }
    }
}

/// On an [`OpenDesignDialogRequest`] (web), drive the asynchronous [`rfd`] picker.
///
/// The picker must be async on wasm (the browser file dialog resolves a JS
/// `Promise`); [`wasm_bindgen_futures::spawn_local`] runs that future to
/// completion on the browser's microtask queue. The future reads the picked
/// file's bytes ([`rfd::FileHandle::read`] → `Vec<u8>`), decodes UTF-8, and sends
/// the result over the channel. [`drain_loaded_design`] picks it up next frame
/// and calls the shared [`load_design_text`]. Coalesces a burst of requests into
/// one dialog, matching the native path.
#[cfg(target_arch = "wasm32")]
fn open_dialog(
    mut requests: MessageReader<OpenDesignDialogRequest>,
    mut dialog_state: ResMut<DesignDialogState>,
    channel: bevy::ecs::system::NonSend<LoadedDesignChannel>,
) {
    if !start_dialog_if_requested(&mut requests, &mut dialog_state) {
        return;
    }

    let sender = channel.sender.clone();
    let picked_file = design_file_dialog().pick_file();
    wasm_bindgen_futures::spawn_local(async move {
        let design_result = load_file_from_dialog(picked_file).await;
        send_loaded_design_result(&sender, design_result);
    });
}

fn start_dialog_if_requested(
    requests: &mut MessageReader<OpenDesignDialogRequest>,
    dialog_state: &mut DesignDialogState,
) -> bool {
    if requests.read().count() == 0 || dialog_state.open {
        return false;
    }

    dialog_state.open = true;
    true
}

fn send_loaded_design_result(
    sender: &std::sync::mpsc::Sender<LoadedDesignResult>,
    design_result: LoadedDesignResult,
) {
    if sender.send(design_result).is_err() {
        warn!("design load dropped: receiver gone (app shutting down?)");
    }
}

#[cfg(target_arch = "wasm32")]
async fn load_file_from_dialog(
    picked_file: impl std::future::Future<Output = Option<rfd::FileHandle>>,
) -> LoadedDesignResult {
    let Some(handle) = picked_file.await else {
        return LoadedDesignResult::Dismissed;
    };

    decode_dialog_file(handle.file_name(), handle.read().await)
}

fn design_file_dialog() -> rfd::AsyncFileDialog {
    rfd::AsyncFileDialog::new()
        .add_filter("Design files", &["csv", "json"])
        .add_filter("Coil CSV", &["csv"])
        .add_filter("Viewer artifact JSON", &["json"])
}

#[cfg(target_arch = "wasm32")]
fn decode_dialog_file(source_name: String, bytes: Vec<u8>) -> LoadedDesignResult {
    match String::from_utf8(bytes) {
        Ok(text) => LoadedDesignResult::Loaded { source_name, text },
        Err(err) => LoadedDesignResult::Error(format!(
            "picked design file '{source_name}' is not valid UTF-8: {err}"
        )),
    }
}

/// Drain design text delivered by the async picker and feed it through the shared
/// [`load_design_text`]. Runs every frame; a frame with no delivered file is a
/// cheap empty drain.
fn drain_loaded_design(
    channel: bevy::ecs::system::NonSend<LoadedDesignChannel>,
    mut dialog_state: ResMut<DesignDialogState>,
    mut commands: Commands,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    root: Query<Entity, With<MachineRoot>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    mut generated: ResMut<DynamicGeneratedCoils>,
    mut loaded_design: ResMut<LoadedDesignInfo>,
    mut load_status: ResMut<DesignLoadStatus>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    while let Ok(design_result) = channel.receiver.try_recv() {
        dialog_state.open = false;
        match design_result {
            LoadedDesignResult::Loaded { source_name, text } => load_design_text(
                &source_name,
                &text,
                &mut commands,
                &mut app_params,
                &mut coils,
                &root,
                &mut meshes,
                &mut materials,
                &mut generated,
                &mut loaded_design,
                &mut load_status,
                &mut coils_changed,
            ),
            LoadedDesignResult::Error(message) => reject_load(&message, &mut load_status),
            LoadedDesignResult::Dismissed => (),
        }
    }
}

/// The shared load pipeline: infer CSV vs viewer artifact JSON, swap in the new
/// params/coils (and optional generated meshes), and fire [`CoilsChanged`] so the
/// spine recomputes the reports and the coils plugin rebuilds its meshes.
///
/// On a successful parse the swap is atomic from a frame's perspective: both the
/// params overlay and the coils replacement land before `CoilsChanged` is
/// written, so every downstream reader sees a consistent dataset. The metadata
/// is applied first (a recompute needs the new contract values, e.g. an updated
/// winding radius or coil-coil limit, alongside the new coils).
///
/// On [`CsvParseError::NoCoils`] the load is rejected loudly and the current
/// dataset is preserved — a malformed or empty file never silently blanks the
/// view. (A visible warning banner is a later UI polish item; the `warn!` is
/// the honest signal until then.)
fn load_design_text(
    source_name: &str,
    text: &str,
    commands: &mut Commands,
    app_params: &mut AppParams,
    coils: &mut Coils,
    root: &Query<Entity, With<MachineRoot>>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    generated: &mut DynamicGeneratedCoils,
    loaded_design: &mut LoadedDesignInfo,
    load_status: &mut DesignLoadStatus,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    match infer_file_kind(source_name, text) {
        DesignFileKind::Csv => load_coils(
            source_name,
            text,
            commands,
            app_params,
            coils,
            generated,
            loaded_design,
            load_status,
            coils_changed,
        ),
        DesignFileKind::RenderArtifactJson => load_render_artifact(
            source_name,
            text,
            commands,
            app_params,
            coils,
            root,
            meshes,
            materials,
            generated,
            loaded_design,
            load_status,
            coils_changed,
        ),
    }
}

fn load_coils(
    source_name: &str,
    text: &str,
    commands: &mut Commands,
    app_params: &mut AppParams,
    coils: &mut Coils,
    generated: &mut DynamicGeneratedCoils,
    loaded_design: &mut LoadedDesignInfo,
    load_status: &mut DesignLoadStatus,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    match parse_coil_csv(text) {
        Ok(parsed) => {
            app_params
                .0
                .apply_meta(parsed.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            coils.0 = parsed.coils;
            clear_generated_meshes(commands, generated);
            *loaded_design = LoadedDesignInfo::csv(source_name, coils.0.len());
            mark_loaded(
                &format!("loaded {} coils from CSV '{}'", coils.0.len(), source_name),
                load_status,
            );
            coils_changed.write(CoilsChanged);
            info!("loaded {} coils from CSV '{}'", coils.0.len(), source_name);
        }
        Err(err @ CsvParseError::NoCoils) => {
            reject_load(
                &format!("CSV load rejected for '{source_name}': {err}; keeping current coils"),
                load_status,
            );
        }
    }
}

fn load_render_artifact(
    source_name: &str,
    text: &str,
    commands: &mut Commands,
    app_params: &mut AppParams,
    coils: &mut Coils,
    root: &Query<Entity, With<MachineRoot>>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    generated: &mut DynamicGeneratedCoils,
    loaded_design: &mut LoadedDesignInfo,
    load_status: &mut DesignLoadStatus,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    match parse_boozer_render_artifact(text) {
        Ok(artifact) => {
            match replace_generated_meshes(commands, root, meshes, materials, generated, &artifact)
            {
                Ok(()) => {
                    app_params.0 = artifact.to_params();
                    coils.0 = artifact.to_coil_set();
                    *loaded_design = loaded_info_from_artifact(source_name, &artifact);
                    mark_loaded(
                        &format!(
                            "loaded {} coils from viewer artifact '{}'",
                            coils.0.len(),
                            source_name
                        ),
                        load_status,
                    );
                    coils_changed.write(CoilsChanged);
                    info!(
                        "loaded {} coils and {} generated mesh triangles from viewer artifact '{}'",
                        coils.0.len(),
                        artifact.mesh_triangle_count(),
                        source_name
                    );
                }
                Err(message) => reject_load(&message, load_status),
            }
        }
        Err(err) => reject_load(
            &format!("JSON load rejected for '{source_name}': {err}; keeping current coils"),
            load_status,
        ),
    }
}

fn replace_generated_meshes(
    commands: &mut Commands,
    root: &Query<Entity, With<MachineRoot>>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    generated: &mut DynamicGeneratedCoils,
    artifact: &BoozerRenderArtifact,
) -> Result<(), String> {
    if artifact.generated_meshes.is_empty() {
        clear_generated_meshes(commands, generated);
        return Ok(());
    }
    let root = root
        .single()
        .map_err(|_| "could not attach generated meshes: MachineRoot missing".to_string())?;
    clear_generated_meshes(commands, generated);
    for rendered in &artifact.generated_meshes {
        let handle = meshes.add(to_bevy_mesh(rendered.to_geom_mesh()));
        let material = materials.add(clip_material(Group::GeneratedCoil.material()));
        let entity = commands
            .spawn((
                Mesh3d(handle),
                MeshMaterial3d(material),
                GroupTag(Group::GeneratedCoil),
                PartLabel(rendered.id.clone()),
                Group::GeneratedCoil.default_visibility(),
                ChildOf(root),
            ))
            .id();
        generated.entities.push(entity);
    }
    Ok(())
}

fn clear_generated_meshes(commands: &mut Commands, generated: &mut DynamicGeneratedCoils) {
    for entity in generated.entities.drain(..) {
        commands.entity(entity).despawn();
    }
}

fn loaded_info_from_artifact(
    _source_name: &str,
    artifact: &BoozerRenderArtifact,
) -> LoadedDesignInfo {
    LoadedDesignInfo {
        source_name: artifact.source.display_name.clone(),
        source_kind: "boozer_render_artifact".to_string(),
        coil_count: artifact.coils.len(),
        mesh_triangle_count: artifact.mesh_triangle_count(),
        contract_family: Some(artifact.source.contract_family.clone()),
        source_object_class: Some(artifact.source.source_object_class.clone()),
        conversion_mode: Some(artifact.source.conversion_mode.clone()),
        source_sha256: Some(artifact.source.source_sha256.clone()),
        vacuum_lineage_ok: Some(artifact.source.vacuum_lineage_ok),
        finite_current_lineage_ok: Some(artifact.source.finite_current_lineage_ok),
        promotion_eligible: Some(artifact.source.promotion_eligible),
        validation_mean_mm: artifact
            .validation
            .and_then(|validation| validation.mean_surface_offset_mm),
        validation_max_mm: artifact
            .validation
            .and_then(|validation| validation.max_surface_offset_mm),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn source_name_for_path(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("design file")
        .to_string()
}

fn infer_file_kind(source_name: &str, text: &str) -> DesignFileKind {
    let lower = source_name.to_ascii_lowercase();
    if lower.ends_with(".json") || text.trim_start().starts_with(['{', '[']) {
        DesignFileKind::RenderArtifactJson
    } else {
        DesignFileKind::Csv
    }
}

fn mark_loaded(message: &str, load_status: &mut DesignLoadStatus) {
    load_status.severity = DesignLoadSeverity::Info;
    load_status.message = Some(message.to_string());
}

fn reject_load(message: &str, load_status: &mut DesignLoadStatus) {
    load_status.severity = DesignLoadSeverity::Error;
    load_status.message = Some(message.to_string());
    warn!("{message}");
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use hbt_clearance_core::{parse_coil_csv, Params};

    const SAMPLE_CSV: &str = include_str!("../../../assets/sample_coils.csv");
    const BOOZER_ARTIFACT: &str =
        include_str!("../../core/tests/fixtures/boozer_render_artifact.json");
    static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn dropped_viewer_artifact_loads_coils_and_generated_meshes() {
        let artifact_path = write_temp_design(BOOZER_ARTIFACT);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: artifact_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_name, "surf_opt_boozer_surface.json");
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 2);
        assert_eq!(loaded_design.mesh_triangle_count, 1);
        assert_eq!(
            loaded_design.contract_family.as_deref(),
            Some("baseline_original_vacuum")
        );
        assert_eq!(
            loaded_design.source_object_class.as_deref(),
            Some("BoozerSurface")
        );
        assert_eq!(
            loaded_design.conversion_mode.as_deref(),
            Some("generated_solid")
        );

        assert_eq!(app.world().resource::<Coils>().0.len(), 2);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            1
        );

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);
        assert!(load_status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("viewer artifact")));

        std::fs::remove_file(artifact_path).expect("temporary drop fixture should be removable");
    }

    fn drop_test_app() -> App {
        let parsed = parse_coil_csv(SAMPLE_CSV).expect("sample CSV should parse");
        let mut params = Params::default();
        params.apply_meta(
            parsed
                .meta
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );

        let mut app = App::new();
        app.add_message::<FileDragAndDrop>()
            .add_message::<CoilsChanged>()
            .insert_resource(AppParams(params))
            .insert_resource(Coils(parsed.coils))
            .insert_resource(LoadedDesignInfo::csv("sample_coils.csv", 10))
            .insert_resource(DesignLoadStatus::default())
            .insert_resource(DynamicGeneratedCoils::default())
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<ClipMaterial>::default())
            .add_systems(Update, accept_dropped_files);
        app.world_mut().spawn(MachineRoot);
        app
    }

    fn write_temp_design(text: &str) -> PathBuf {
        let unique_id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hbt_viewer_drop_fixture_{}_{}.json",
            std::process::id(),
            unique_id
        ));
        std::fs::write(&path, text).expect("temporary drop fixture should be writable");
        path
    }
}
