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
//! never interpreted here; native loads resolve a same-directory
//! `<raw-stem>.viewer.json` sidecar when present, otherwise they reject with
//! converter guidance.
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

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use bevy::tasks::IoTaskPool;
use hbt_clearance_core::{
    decode_boozer_surface_json, parse_boozer_render_artifact, parse_coil_csv, BoozerRenderArtifact,
    CsvParseError, RenderArtifactError,
};
use std::path::{Path, PathBuf};

use crate::coils::to_bevy_mesh;
use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    AppParams, CoilSolidTag, Coils, CoilsChanged, DesignLoadSeverity, DesignLoadStatus, Group,
    LoadedDesignEntityTag, LoadedDesignId, LoadedDesignInfo, LoadedJsonDesigns, MachineRoot,
    PartLabel,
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
            .init_resource::<DropHover>()
            .insert_non_send_resource(LoadedDesignChannel::new())
            .add_systems(Update, request_dialog_on_shortcut);

        #[cfg(not(target_arch = "wasm32"))]
        app.add_systems(
            Update,
            (
                open_dialog,
                track_drop_hover,
                accept_dropped_files,
                drain_loaded_design,
            ),
        );

        #[cfg(target_arch = "wasm32")]
        app.add_systems(Update, (open_dialog, drain_loaded_design));
    }
}

/// Whether a file is currently being dragged over the window (native drag-drop).
/// Set by [`track_drop_hover`] from the `FileDragAndDrop::Hovered*` events and read
/// by `ui::update_drop_affordance` to highlight the load target and show "Drop to
/// load". The single source of truth for the in-flight-drag affordance; cleared on
/// drop or cancel. Web carries no hover events, so it stays `false` there.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct DropHover(pub bool);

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
    entities: Vec<DynamicGeneratedMesh>,
}

#[derive(Debug, Clone, Copy)]
struct DynamicGeneratedMesh {
    entity: Entity,
}

#[derive(Resource, Debug, Clone, Copy, Default)]
struct DesignDialogState {
    open: bool,
}

#[derive(SystemParam)]
struct DesignLoadParams<'w, 's> {
    commands: Commands<'w, 's>,
    app_params: ResMut<'w, AppParams>,
    coils: ResMut<'w, Coils>,
    root: Query<'w, 's, Entity, With<MachineRoot>>,
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<ClipMaterial>>,
    generated: ResMut<'w, DynamicGeneratedCoils>,
    loaded_jsons: ResMut<'w, LoadedJsonDesigns>,
    loaded_design: ResMut<'w, LoadedDesignInfo>,
    load_status: ResMut<'w, DesignLoadStatus>,
    coils_changed: MessageWriter<'w, CoilsChanged>,
}

#[derive(Debug)]
enum LoadedDesignResult {
    Loaded {
        source_name: String,
        source_path: Option<PathBuf>,
        text: String,
    },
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
/// key is held. Inert while flying — a native modal over a locked, hidden
/// cursor is a trap; exit fly (`Esc`) first.
fn request_dialog_on_shortcut(
    keys: Res<ButtonInput<KeyCode>>,
    mode: Res<crate::camera::CameraMode>,
    mut requests: MessageWriter<OpenDesignDialogRequest>,
) {
    if *mode == crate::camera::CameraMode::Cad && keys.just_pressed(KeyCode::KeyL) {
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

    let source_path = handle.path().to_path_buf();
    match std::fs::read_to_string(&source_path) {
        Ok(text) => LoadedDesignResult::Loaded {
            source_name: source_name_for_path(&source_path),
            source_path: Some(source_path),
            text,
        },
        Err(err) => LoadedDesignResult::Error(format!(
            "could not read design file '{}': {err}",
            source_path.display()
        )),
    }
}

/// Drive the [`DropHover`] affordance flag (native): a `HoveredFile` sets it, a
/// `HoveredFileCanceled` or `DroppedFile` clears it. Read once per frame and only
/// written on a real change so the UI reflection (`ui::update_drop_affordance`)
/// stays change-detected. Runs before [`accept_dropped_files`] consumes the drop.
#[cfg(not(target_arch = "wasm32"))]
fn track_drop_hover(mut drags: MessageReader<FileDragAndDrop>, mut hover: ResMut<DropHover>) {
    let Some(target) = drop_hover_target(drags.read()) else {
        return;
    };
    if hover.0 != target {
        hover.0 = target;
    }
}

/// The [`DropHover`] value implied by a frame's drag events, or `None` when no event
/// changes it. A `HoveredFile` means a drag is in flight (`true`); a cancel or a drop
/// ends it (`false`). The last event in the frame wins. Pure over the events, so the
/// hover state machine is unit-tested without a window.
#[cfg(not(target_arch = "wasm32"))]
fn drop_hover_target<'a>(events: impl Iterator<Item = &'a FileDragAndDrop>) -> Option<bool> {
    let mut target = None;
    for event in events {
        target = match event {
            FileDragAndDrop::HoveredFile { .. } => Some(true),
            FileDragAndDrop::HoveredFileCanceled { .. } | FileDragAndDrop::DroppedFile { .. } => {
                Some(false)
            }
        };
    }
    target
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
fn accept_dropped_files(mut drops: MessageReader<FileDragAndDrop>, mut load: DesignLoadParams) {
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            match std::fs::read_to_string(path_buf) {
                Ok(text) => load_design_text(
                    &source_name_for_path(path_buf),
                    Some(path_buf),
                    &text,
                    &mut load,
                ),
                Err(err) => reject_load(
                    &format!("could not read design file '{}': {err}", path_buf.display()),
                    &mut load.load_status,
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
        Ok(text) => LoadedDesignResult::Loaded {
            source_name,
            source_path: None,
            text,
        },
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
    mut load: DesignLoadParams,
) {
    while let Ok(design_result) = channel.receiver.try_recv() {
        dialog_state.open = false;
        match design_result {
            LoadedDesignResult::Loaded {
                source_name,
                source_path,
                text,
            } => load_design_text(&source_name, source_path.as_deref(), &text, &mut load),
            LoadedDesignResult::Error(message) => reject_load(&message, &mut load.load_status),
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
    source_path: Option<&Path>,
    text: &str,
    load: &mut DesignLoadParams,
) {
    match infer_file_kind(source_name, text) {
        DesignFileKind::Csv => load_coils(source_name, text, load),
        DesignFileKind::RenderArtifactJson => {
            load_render_artifact(source_name, source_path, text, load)
        }
    }
}

fn load_coils(source_name: &str, text: &str, load: &mut DesignLoadParams) {
    match parse_coil_csv(text) {
        Ok(parsed) => {
            load.app_params
                .0
                .apply_meta(parsed.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            load.coils.0 = parsed.coils;
            clear_generated_meshes(&mut load.commands, &mut load.generated);
            *load.loaded_jsons = LoadedJsonDesigns::default();
            *load.loaded_design = LoadedDesignInfo::csv(source_name, load.coils.0.len());
            mark_loaded(
                &format!(
                    "loaded {} coils from CSV '{}'",
                    load.coils.0.len(),
                    source_name
                ),
                &mut load.load_status,
            );
            load.coils_changed.write(CoilsChanged);
            info!(
                "loaded {} coils from CSV '{}'",
                load.coils.0.len(),
                source_name
            );
        }
        Err(err @ CsvParseError::NoCoils) => {
            reject_load(
                &format!("CSV load rejected for '{source_name}': {err}; keeping current coils"),
                &mut load.load_status,
            );
        }
    }
}

fn load_render_artifact(
    source_name: &str,
    source_path: Option<&Path>,
    text: &str,
    load: &mut DesignLoadParams,
) {
    #[cfg(target_arch = "wasm32")]
    let _ = source_path;

    match parse_boozer_render_artifact(text) {
        Ok(artifact) => {
            if let Err(message) = apply_render_artifact(source_name, artifact, load) {
                reject_load(&message, &mut load.load_status);
            }
        }
        Err(RenderArtifactError::RawSimsoptJson) => {
            // Decode the raw graph in-process first; this needs no filesystem, so
            // it also gives the web build raw-JSON loading. The converter sidecar
            // remains the fallback for inputs the decoder does not handle.
            match decode_boozer_surface_json(text, source_name) {
                Ok(artifact) => {
                    if let Err(message) = apply_render_artifact(source_name, artifact, load) {
                        reject_load(&message, &mut load.load_status);
                    }
                    return;
                }
                Err(decode_error) => warn!(
                    "in-process decode of raw Simsopt JSON '{source_name}' failed ({decode_error}); trying converter sidecar"
                ),
            }

            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = source_path {
                match load_raw_simsopt_sidecar(path, load) {
                    Ok(()) => return,
                    Err(message) => {
                        reject_load(&message, &mut load.load_status);
                        return;
                    }
                }
            }
            reject_load(
                &raw_simsopt_rejection_message(source_name),
                &mut load.load_status,
            );
        }
        Err(err) => reject_load(
            &format!("JSON load rejected for '{source_name}': {err}; keeping current coils"),
            &mut load.load_status,
        ),
    }
}

fn apply_render_artifact(
    source_name: &str,
    artifact: BoozerRenderArtifact,
    load: &mut DesignLoadParams,
) -> Result<(), String> {
    let info = loaded_info_from_artifact(source_name, &artifact);
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();
    let design_id = load.loaded_jsons.add(info.clone(), params, coils);

    spawn_generated_meshes(
        &mut load.commands,
        &load.root,
        &mut load.meshes,
        &mut load.materials,
        &mut load.generated,
        design_id,
        &artifact,
    )?;
    load.app_params.0 = load.loaded_jsons.active_params();
    load.coils.0 = load.loaded_jsons.visible_coils();
    *load.loaded_design = info;
    mark_loaded(
        &format!(
            "loaded {} coils from viewer artifact '{}'",
            load.loaded_design.coil_count, source_name
        ),
        &mut load.load_status,
    );
    load.coils_changed.write(CoilsChanged);
    info!(
        "loaded {} coils and {} generated mesh triangles from viewer artifact '{}'",
        load.coils.0.len(),
        artifact.mesh_triangle_count(),
        source_name
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn load_raw_simsopt_sidecar(raw_path: &Path, load: &mut DesignLoadParams) -> Result<(), String> {
    let sidecar_path = viewer_sidecar_path(raw_path);
    if !sidecar_path.exists() {
        return Err(raw_simsopt_sidecar_missing_message(raw_path, &sidecar_path));
    }
    let sidecar_text = std::fs::read_to_string(&sidecar_path).map_err(|err| {
        format!(
            "could not read viewer sidecar '{}': {err}; keeping current coils",
            sidecar_path.display()
        )
    })?;
    let sidecar_name = source_name_for_path(&sidecar_path);
    let artifact = parse_boozer_render_artifact(&sidecar_text).map_err(|err| {
        format!(
            "JSON load rejected for '{}': viewer sidecar '{}' is invalid: {err}; keeping current coils",
            source_name_for_path(raw_path),
            sidecar_name
        )
    })?;
    apply_render_artifact(&sidecar_name, artifact, load)?;
    info!(
        "raw Simsopt JSON '{}' loaded through viewer sidecar '{}'",
        raw_path.display(),
        sidecar_path.display()
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn viewer_sidecar_path(raw_path: &Path) -> PathBuf {
    let Some(stem) = raw_path.file_stem().and_then(|name| name.to_str()) else {
        return raw_path.with_file_name("design.viewer.json");
    };
    raw_path.with_file_name(format!("{stem}.viewer.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn raw_simsopt_sidecar_missing_message(raw_path: &Path, sidecar_path: &Path) -> String {
    format!(
        "JSON load rejected for '{}': raw Simsopt/SIMSON BoozerSurface JSON needs converter sidecar '{}'; run viewer_export.py, then drop the raw file again or drop the sidecar; keeping current coils",
        source_name_for_path(raw_path),
        source_name_for_path(sidecar_path)
    )
}

fn raw_simsopt_rejection_message(source_name: &str) -> String {
    format!(
        "JSON load rejected for '{source_name}': raw Simsopt/SIMSON BoozerSurface JSON needs converter output; drop a viewer artifact .json; keeping current coils"
    )
}

fn spawn_generated_meshes(
    commands: &mut Commands,
    root: &Query<Entity, With<MachineRoot>>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    generated: &mut DynamicGeneratedCoils,
    design_id: LoadedDesignId,
    artifact: &BoozerRenderArtifact,
) -> Result<(), String> {
    if artifact.generated_meshes.is_empty() {
        return Ok(());
    }
    let root = root
        .single()
        .map_err(|_| "could not attach generated meshes: MachineRoot missing".to_string())?;
    for rendered in &artifact.generated_meshes {
        let handle = meshes.add(to_bevy_mesh(rendered.to_geom_mesh()));
        let material = materials.add(clip_material(Group::GeneratedCoil.material()));
        let entity = commands
            .spawn((
                Mesh3d(handle),
                MeshMaterial3d(material),
                LoadedDesignEntityTag { design_id },
                CoilSolidTag {
                    mesh_id: rendered.id.clone(),
                    design_id: Some(design_id),
                    fallback_group: Group::GeneratedCoil,
                },
                PartLabel(rendered.id.clone()),
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        generated.entities.push(DynamicGeneratedMesh { entity });
    }
    Ok(())
}

fn clear_generated_meshes(commands: &mut Commands, generated: &mut DynamicGeneratedCoils) {
    for mesh in generated.entities.drain(..) {
        commands.entity(mesh.entity).despawn();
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
    use hbt_clearance_core::{CoilSet, Params};

    const BOOZER_ARTIFACT: &str =
        include_str!("../../core/tests/fixtures/boozer_render_artifact.json");
    const RAW_BANANA_JSON: &str =
        include_str!("../../core/tests/fixtures/boozer_raw_edge_m13.json");
    static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn drop_hover_target_tracks_in_flight_drag() {
        let window = Entity::PLACEHOLDER;
        let hovered = FileDragAndDrop::HoveredFile {
            window,
            path_buf: PathBuf::from("x.json"),
        };
        let canceled = FileDragAndDrop::HoveredFileCanceled { window };
        let dropped = FileDragAndDrop::DroppedFile {
            window,
            path_buf: PathBuf::from("x.json"),
        };

        // No events this frame → no change.
        assert_eq!(drop_hover_target([].iter()), None);
        // A hover means a drag is in flight.
        assert_eq!(drop_hover_target([&hovered].into_iter()), Some(true));
        // A cancel or a drop ends it.
        assert_eq!(drop_hover_target([&canceled].into_iter()), Some(false));
        assert_eq!(drop_hover_target([&dropped].into_iter()), Some(false));
        // The last event in a frame wins (hover then drop → cleared).
        assert_eq!(
            drop_hover_target([&hovered, &dropped].into_iter()),
            Some(false)
        );
    }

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
        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 1);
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

    #[test]
    fn dropped_viewer_artifacts_accumulate_visible_designs() {
        let first_path = write_temp_design(BOOZER_ARTIFACT);
        let second_path = write_temp_design(BOOZER_ARTIFACT);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        for path in [&first_path, &second_path] {
            app.world_mut().write_message(FileDragAndDrop::DroppedFile {
                window,
                path_buf: path.clone(),
            });
            app.update();
        }

        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 2);
        assert_eq!(app.world().resource::<Coils>().0.len(), 4);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            2
        );

        std::fs::remove_file(first_path).expect("first temporary fixture should be removable");
        std::fs::remove_file(second_path).expect("second temporary fixture should be removable");
    }

    #[test]
    fn dropped_raw_simsopt_json_loads_viewer_sidecar() {
        let raw_path = write_temp_design(
            r#"{
                "@class": "SIMSON",
                "simsopt_objs": {
                    "BoozerSurface1": {
                        "@module": "simsopt.geo.boozersurface",
                        "@class": "BoozerSurface"
                    }
                },
                "lower_bounds": [-Infinity]
            }"#,
        );
        let sidecar_path = viewer_sidecar_path(&raw_path);
        std::fs::write(&sidecar_path, BOOZER_ARTIFACT)
            .expect("temporary sidecar fixture should be writable");
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_name, "surf_opt_boozer_surface.json");
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 2);
        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 1);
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

        std::fs::remove_file(raw_path).expect("temporary raw fixture should be removable");
        std::fs::remove_file(sidecar_path).expect("temporary sidecar should be removable");
    }

    #[test]
    fn dropped_raw_simsopt_json_without_sidecar_preserves_current_coils() {
        let raw_path = write_temp_design(
            r#"{
                "@class": "SIMSON",
                "simsopt_objs": {
                    "BoozerSurface1": {
                        "@module": "simsopt.geo.boozersurface",
                        "@class": "BoozerSurface"
                    }
                }
            }"#,
        );
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        // A rejected load preserves the boot state — the bundled default source.
        assert_eq!(
            loaded_design.source_name,
            crate::state::BUNDLED_DEFAULT_SOURCE_NAME
        );
        assert_eq!(app.world().resource::<Coils>().0.len(), 0);
        assert!(app
            .world()
            .resource::<LoadedJsonDesigns>()
            .designs
            .is_empty());
        assert!(app
            .world()
            .resource::<DynamicGeneratedCoils>()
            .entities
            .is_empty());

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Error);
        assert!(load_status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("converter sidecar")));

        std::fs::remove_file(raw_path).expect("temporary raw fixture should be removable");
    }

    #[test]
    fn dropped_raw_banana_json_decodes_in_process_without_sidecar() {
        // A real banana run (BiotSavart + CurveCWSFourierCPP coils) with no
        // sidecar next to it loads purely through the in-process decoder.
        let raw_path = write_temp_design(RAW_BANANA_JSON);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 10);
        assert_eq!(
            loaded_design.conversion_mode.as_deref(),
            Some("centerline_only")
        );

        assert_eq!(app.world().resource::<Coils>().0.len(), 10);
        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 1);
        // centerline_only emits no precomputed mesh overlay; the coils plugin
        // rebuilds each U-channel frame from the centerline instead.
        assert!(app
            .world()
            .resource::<DynamicGeneratedCoils>()
            .entities
            .is_empty());

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);
        assert!(load_status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("viewer artifact")));

        std::fs::remove_file(raw_path).expect("temporary raw fixture should be removable");
    }

    fn drop_test_app() -> App {
        let mut app = App::new();
        app.add_message::<FileDragAndDrop>()
            .add_message::<CoilsChanged>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Coils(CoilSet::default()))
            .insert_resource(LoadedJsonDesigns::default())
            .insert_resource(LoadedDesignInfo::none())
            .insert_resource(DesignLoadStatus::default())
            .insert_resource(DynamicGeneratedCoils::default())
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<ClipMaterial>::default())
            .add_systems(Update, accept_dropped_files);
        app.world_mut().spawn(MachineRoot);
        app
    }

    #[test]
    fn generated_design_solids_spawn_with_default_generated_material() {
        let artifact_path = write_temp_design(BOOZER_ARTIFACT);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: artifact_path.clone(),
        });
        app.update(); // load: solids spawn via commands

        let solid = app.world().resource::<DynamicGeneratedCoils>().entities[0].entity;
        let default_material = Group::GeneratedCoil.material();
        let (color, emissive) = solid_look(&app, solid);
        assert_eq!(
            color, default_material.base_color,
            "spawned generated solids start from the normal material before the color plugin pass"
        );
        assert_eq!(emissive, default_material.emissive);

        std::fs::remove_file(artifact_path).expect("temporary drop fixture should be removable");
    }

    /// The solid entity's current material base colour + emissive.
    fn solid_look(app: &App, entity: Entity) -> (Color, LinearRgba) {
        let handle = app
            .world()
            .entity(entity)
            .get::<MeshMaterial3d<ClipMaterial>>()
            .expect("design solid has a material")
            .0
            .clone();
        let materials = app.world().resource::<Assets<ClipMaterial>>();
        let material = materials.get(&handle).expect("material asset exists");
        (material.base.base_color, material.base.emissive)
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
