//! Design-file drag-drop / file-dialog load + recompute.
//!
//! Ports the HTML viewer's two CSV ingest paths onto the Bevy spine and extends
//! them to viewer-owned Boozer render artifacts:
//!
//! 1. **Drag-drop** a `.csv`, `.eqdsk`, umbilic `.txt`, or viewer artifact `.json`
//!    onto the window (`FileDragAndDrop::DroppedFile`). Native desktop only:
//!    - **macOS / Windows / Linux X11**: winit delivers drops; Bevy maps them here.
//!    - **Linux Wayland**: winit has no DnD; the `wayland_dnd` module injects the
//!      same `FileDragAndDrop` messages (feature `wayland_dnd`, default on).
//!
//!    On web, Bevy carries no drop bytes — use the rfd button until a canvas
//!    listener is added.
//! 2. The UI's **"Load design" button** (or the `L` shortcut) opens an async
//!    [`rfd::AsyncFileDialog`], which returns the picked file's bytes. The async
//!    path keeps native Bevy frames responsive while a platform file panel is open
//!    and is required on web because the browser sandbox cannot read arbitrary
//!    filesystem paths.
//!
//! Both feed the shared [`load_design_text`] sink. CSV stays on the historical
//! path (`parse_coil_csv` → `Params::apply_meta` → swap `AppParams` + `Coils`);
//! JSON can be the stable viewer artifact parsed by [`parse_boozer_render_artifact`]
//! or, on native builds, raw Simsopt `SIMSON`/`BoozerSurface`/surface JSON decoded
//! into a viewer-owned artifact. Native raw Simsopt loads decode in-process first
//! and use a same-directory `<raw-stem>.viewer.json` sidecar as fallback; native
//! EQDSK loads require that sidecar because EQDSK conversion lives outside the app.
//!
//! **Cross-platform file acquisition** is the usual thing that differs between
//! native and web:
//! - Native (`#[cfg(not(target_arch = "wasm32"))]`): drag-drop reads the dropped
//!   `path_buf` directly; the button spawns a Bevy IO task that drives
//!   [`rfd::AsyncFileDialog`].
//! - Web (`#[cfg(target_arch = "wasm32")]`): the button spawns an async task
//!   (`wasm_bindgen_futures::spawn_local`) that drives [`rfd::AsyncFileDialog`].
//!   Both dialog paths send decoded design text back into the Bevy world over an
//!   `mpsc` channel; a polling system drains it and calls the *same*
//!   [`load_design_text`]. Acquisition diverges; raw EQDSK handling is also
//!   target-specific because native can resolve a sidecar path while web can only
//!   load preconverted `.viewer.json` bytes.
//!
//! Design text and the on-disk file are external input, so every failure on that
//! boundary is surfaced loudly rather than swallowed: a bad drop, unreadable file,
//! unsupported raw Simsopt JSON, or invalid artifact leaves the current dataset
//! untouched and records why in [`DesignLoadStatus`].

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use bevy::tasks::IoTaskPool;
use hbt_clearance_core::{
    decode_boozer_surface_json, decode_flux_surface_render_artifact, decode_umbilic_coil_txt,
    parse_boozer_render_artifact, parse_coil_csv, BoozerDecodeError, BoozerRenderArtifact,
    CsvParseError, FluxSurfaceMesh, RenderArtifactError,
};
#[cfg(not(target_arch = "wasm32"))]
use hbt_clearance_core::{decode_flux_surface_set_render_artifact, FluxSurfaceInput};
use std::path::{Path, PathBuf};

use crate::coils::to_bevy_mesh;
use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    AppParams, CoilSolidTag, Coils, CoilsChanged, DesignLoadSeverity, DesignLoadStatus,
    FluxSurfaceDisplay, FluxSurfaceTag, Group, LoadedDesignEntityTag, LoadedDesignId,
    LoadedDesignInfo, LoadedJsonDesigns, MachineRoot, PartLabel,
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
            .add_message::<RemoveDesignRequest>()
            .init_resource::<DynamicGeneratedCoils>()
            .init_resource::<DesignDialogState>()
            .init_resource::<DropHover>()
            .insert_non_send_resource(LoadedDesignChannel::new())
            .add_systems(
                Update,
                (
                    request_dialog_on_shortcut,
                    apply_remove_requests,
                    sync_design_entity_visibility,
                    sync_flux_surface_materials,
                ),
            );

        #[cfg(not(target_arch = "wasm32"))]
        app.init_resource::<SessionState>().add_systems(
            Update,
            (
                open_dialog,
                track_drop_hover,
                accept_dropped_files,
                drain_loaded_design,
                restore_session,
                persist_session,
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

/// Buffered request to permanently forget a loaded design — the per-record "Remove"
/// button. The UI writes it; [`apply_remove_requests`] consumes it. Kept as a message
/// (rather than mutating state from the button) so the removal — which owns the
/// generated-mesh registry and the dataset recompute — lives in exactly one system
/// and the UI stays decoupled from the design-lifecycle layer, mirroring
/// [`OpenDesignDialogRequest`].
#[derive(Message, Debug, Clone, Copy)]
pub struct RemoveDesignRequest(pub LoadedDesignId);

#[derive(Resource, Debug, Clone, Default)]
struct DynamicGeneratedCoils {
    entities: Vec<DynamicGeneratedMesh>,
}

#[derive(Debug, Clone, Copy)]
struct DynamicGeneratedMesh {
    entity: Entity,
    /// The loaded design this overlay belongs to, so removing one design despawns
    /// only its overlays (and a full CSV reset still clears them all).
    design_id: LoadedDesignId,
}

#[derive(Resource, Debug, Clone, Copy, Default)]
struct DesignDialogState {
    open: bool,
}

/// One-shot guard for [`restore_session`]: it replays the saved design loads exactly
/// once, on the first frame `MachineRoot` exists, then sets `restored` so the replay
/// never repeats and [`persist_session`] knows it is safe to start overwriting the
/// manifest (writing before the restore would clobber the saved session).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Debug, Clone, Copy, Default)]
struct SessionState {
    restored: bool,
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
    /// A raw EQDSK equilibrium file. Native builds resolve an already-generated
    /// `<stem>.viewer.json` sidecar; web builds reject it with an explicit
    /// preconversion-required message rather than falling through to the CSV parser.
    Eqdsk,
    /// An umbilic coil frame table (whitespace columns `pos · tan · norm · binorm`),
    /// decoded in-process by [`decode_umbilic_coil_txt`] into a frame-carrying
    /// artifact. Detected by [`is_umbilic_frame_table`], not extension alone.
    UmbilicTxt,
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
    match read_design_path(&source_path) {
        Ok(text) => LoadedDesignResult::Loaded {
            source_name: source_name_for_path(&source_path),
            source_path: Some(source_path),
            text,
        },
        Err(err) => LoadedDesignResult::Error(err),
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

/// Handle files dropped onto the window (native desktop).
///
/// macOS, Windows, and Linux X11: winit → Bevy `FileDragAndDrop`.
/// Linux Wayland: the `wayland_dnd` module injects the same messages (winit has none).
/// Hover/cancel variants are ignored for loading (hover only drives [`DropHover`]).
///
/// Web canvas drag-drop is deferred: Bevy's event carries no bytes on web, so a
/// faithful web drop needs a `web-sys` listener. Until then use Load design / `L`.
#[cfg(not(target_arch = "wasm32"))]
fn accept_dropped_files(mut drops: MessageReader<FileDragAndDrop>, mut load: DesignLoadParams) {
    let mut dropped_files = Vec::new();
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            info!("design file dropped: {}", path_buf.display());
            match read_dropped_design_file(path_buf) {
                Ok(file) => dropped_files.push(file),
                Err(message) => reject_load(&message, &mut load.load_status),
            }
        }
    }
    if dropped_files.is_empty() {
        return;
    }
    if try_load_nested_flux_surface_drop(&dropped_files, &mut load) {
        return;
    }
    for file in &dropped_files {
        load_design_text(&file.source_name, Some(&file.path), &file.text, &mut load);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct DroppedDesignFile {
    source_name: String,
    path: PathBuf,
    text: String,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_dropped_design_file(path: &Path) -> Result<DroppedDesignFile, String> {
    let text = read_design_path(path)?;
    Ok(DroppedDesignFile {
        source_name: source_name_for_path(path),
        path: path.to_path_buf(),
        text,
    })
}

/// Read a design file from disk on any desktop OS (macOS / Linux / Windows).
///
/// Uses byte read + UTF-8 decode (with BOM strip) so Windows-exported files that
/// carry a UTF-8 BOM still parse, and so path encoding is left to `std::fs`.
#[cfg(not(target_arch = "wasm32"))]
fn read_design_path(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|err| format!("could not read design file '{}': {err}", path.display()))?;
    decode_design_bytes(bytes)
        .map_err(|err| format!("could not decode design file '{}': {err}", path.display()))
}

/// Decode design-file bytes to UTF-8 text. Strips a leading UTF-8 BOM when present
/// (Windows Notepad and some CAD exporters). Shared by drag-drop and the file dialog.
fn decode_design_bytes(mut bytes: Vec<u8>) -> Result<String, String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    String::from_utf8(bytes).map_err(|err| format!("not valid UTF-8: {err}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn try_load_nested_flux_surface_drop(
    files: &[DroppedDesignFile],
    load: &mut DesignLoadParams,
) -> bool {
    if files.len() < 2
        || !files.iter().all(|file| {
            matches!(
                infer_file_kind(&file.source_name, &file.text),
                DesignFileKind::RenderArtifactJson
            )
        })
    {
        return false;
    }
    let inputs: Vec<FluxSurfaceInput<'_>> = files
        .iter()
        .map(|file| FluxSurfaceInput {
            text: &file.text,
            display_name: &file.source_name,
        })
        .collect();
    match decode_flux_surface_set_render_artifact(&inputs) {
        Ok(artifact) => {
            let source_name = format!("nested flux surface set ({} files)", files.len());
            let source_paths = files.iter().map(|file| file.path.clone()).collect();
            if let Err(message) =
                apply_render_artifact_with_paths(&source_name, artifact, load, source_paths)
            {
                reject_load(&message, &mut load.load_status);
            }
            true
        }
        Err(_) => false,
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
        .add_filter("Design files", &["csv", "json", "txt", "eqdsk"])
        .add_filter("Coil CSV", &["csv"])
        .add_filter("Viewer artifact JSON", &["json"])
        .add_filter("Umbilic coil TXT", &["txt"])
        .add_filter("EQDSK equilibrium", &["eqdsk"])
}

#[cfg(target_arch = "wasm32")]
fn decode_dialog_file(source_name: String, bytes: Vec<u8>) -> LoadedDesignResult {
    match decode_design_bytes(bytes) {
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
        DesignFileKind::Eqdsk => load_eqdsk_lcfs(source_name, source_path, load),
        DesignFileKind::UmbilicTxt => load_umbilic_txt(source_name, source_path, text, load),
    }
}

/// Decode an umbilic coil frame table in-process and apply it through the shared
/// artifact path, so umbilic coils accumulate, persist, and feed clearance exactly
/// like banana artifacts. A malformed table is rejected loudly and the current
/// dataset is preserved, mirroring [`load_render_artifact`].
fn load_umbilic_txt(
    source_name: &str,
    source_path: Option<&Path>,
    text: &str,
    load: &mut DesignLoadParams,
) {
    match decode_umbilic_coil_txt(text, source_name) {
        Ok(artifact) => {
            if let Err(message) = apply_render_artifact(source_name, artifact, load, source_path) {
                reject_load(&message, &mut load.load_status);
            }
        }
        Err(err) => reject_load(
            &format!(
                "umbilic coil load rejected for '{source_name}': {err}; keeping current coils"
            ),
            &mut load.load_status,
        ),
    }
}

fn load_coils(source_name: &str, text: &str, load: &mut DesignLoadParams) {
    match parse_coil_csv(text) {
        Ok(parsed) => {
            let mounting_layout = parsed.meta.iter().find_map(|(key, value)| {
                (key == hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT_META_KEY)
                    .then(|| value.clone())
            });
            load.app_params
                .0
                .apply_meta(parsed.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            load.coils.0 = parsed.coils;
            clear_generated_meshes(&mut load.commands, &mut load.generated);
            *load.loaded_jsons = LoadedJsonDesigns::default();
            *load.loaded_design = LoadedDesignInfo::csv(source_name, load.coils.0.len())
                .with_mounting_layout(mounting_layout);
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
            if let Err(message) = apply_render_artifact(source_name, artifact, load, source_path) {
                reject_load(&message, &mut load.load_status);
            }
        }
        Err(RenderArtifactError::RawSimsoptJson) => {
            // Decode the raw graph in-process first; this needs no filesystem, so
            // it also gives the web build raw-JSON loading. The converter sidecar
            // remains the fallback for inputs the decoder does not handle.
            let decode_error = match decode_boozer_surface_json(text, source_name) {
                Ok(artifact) => {
                    if let Err(message) =
                        apply_render_artifact(source_name, artifact, load, source_path)
                    {
                        reject_load(&message, &mut load.load_status);
                    }
                    return;
                }
                Err(decode_error) => {
                    warn!(
                        "in-process decode of raw Simsopt JSON '{source_name}' failed ({decode_error}); trying converter sidecar"
                    );
                    decode_error
                }
            };

            if matches!(decode_error, BoozerDecodeError::NoBiotSavart) {
                match decode_flux_surface_render_artifact(text, source_name) {
                    Ok(artifact) => {
                        if let Err(message) =
                            apply_render_artifact(source_name, artifact, load, source_path)
                        {
                            reject_load(&message, &mut load.load_status);
                        }
                        return;
                    }
                    Err(surface_error) => {
                        warn!(
                            "in-process flux-surface decode of raw Simsopt JSON '{source_name}' failed ({surface_error}); trying converter sidecar"
                        );
                    }
                }
            }

            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = source_path {
                match load_or_heal_raw_simsopt_sidecar(path, &decode_error, load) {
                    Ok(()) => return,
                    Err(message) => {
                        reject_load(&message, &mut load.load_status);
                        return;
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            let _ = &decode_error;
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

#[cfg(not(target_arch = "wasm32"))]
fn load_eqdsk_lcfs(source_name: &str, source_path: Option<&Path>, load: &mut DesignLoadParams) {
    let Some(path) = source_path else {
        reject_load(
            &format!("EQDSK load rejected for '{source_name}': no source path available"),
            &mut load.load_status,
        );
        return;
    };
    match load_eqdsk_sidecar(path, load) {
        Ok(()) => {}
        Err(message) => reject_load(&message, &mut load.load_status),
    }
}

#[cfg(target_arch = "wasm32")]
fn load_eqdsk_lcfs(source_name: &str, _source_path: Option<&Path>, load: &mut DesignLoadParams) {
    reject_load(
        &format!(
            "EQDSK load rejected for '{source_name}': raw EQDSK needs a native sidecar path; convert to .viewer.json and load that artifact"
        ),
        &mut load.load_status,
    );
}

fn apply_render_artifact(
    source_name: &str,
    artifact: BoozerRenderArtifact,
    load: &mut DesignLoadParams,
    source_path: Option<&Path>,
) -> Result<(), String> {
    apply_render_artifact_with_paths(
        source_name,
        artifact,
        load,
        source_path.map(Path::to_path_buf).into_iter().collect(),
    )
}

fn apply_render_artifact_with_paths(
    source_name: &str,
    artifact: BoozerRenderArtifact,
    load: &mut DesignLoadParams,
    source_paths: Vec<PathBuf>,
) -> Result<(), String> {
    let info = loaded_info_from_artifact(source_name, &artifact);
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();
    let flux_surface_controls = artifact
        .flux_surfaces
        .iter()
        .map(|surface| FluxSurfaceDisplay {
            id: surface.id.clone(),
            volume_label: surface.volume_label,
            visible: true,
            opacity: 0.34,
        })
        .collect();
    let design_id = load.loaded_jsons.add_with_flux_surfaces_from_paths(
        info.clone(),
        params,
        coils,
        flux_surface_controls,
        source_paths,
    );

    spawn_generated_meshes(
        &mut load.commands,
        &load.root,
        &mut load.meshes,
        &mut load.materials,
        &mut load.generated,
        design_id,
        &artifact,
    )?;
    spawn_flux_surfaces(
        &mut load.commands,
        &load.root,
        &mut load.meshes,
        &mut load.materials,
        &mut load.generated,
        design_id,
        &artifact,
    )?;
    *load.loaded_design = info;
    apply_visible_dataset(
        &load.loaded_jsons,
        &mut load.app_params,
        &mut load.coils,
        &mut load.coils_changed,
    );
    let loaded_message = format!(
        "loaded {} coils and {} flux surfaces from viewer artifact '{}'",
        load.loaded_design.coil_count,
        artifact.flux_surfaces.len(),
        source_name
    );
    match flux_surface_load_warning(&artifact) {
        Some(warning) => mark_loaded_warning(
            &format!("{loaded_message}; {warning}"),
            &mut load.load_status,
        ),
        None => mark_loaded(&loaded_message, &mut load.load_status),
    }
    info!(
        "loaded {} coils, {} generated mesh triangles, and {} flux-surface triangles from viewer artifact '{}'",
        load.coils.0.len(),
        artifact.mesh_triangle_count(),
        artifact.flux_surface_triangle_count(),
        source_name
    );
    Ok(())
}

/// Load a raw Simsopt source through its `<stem>.viewer.json` converter sidecar,
/// self-healing the sidecar when it is absent and the in-process decoder bailed
/// only because it met an unsupported curve class (e.g. a finite-build
/// `CurveFilament` run).
///
/// Control flow:
/// 1. Sidecar already on disk → load it (the historical path; covers a
///    hand-run converter and any decode failure that left a usable sidecar).
/// 2. No sidecar AND `decode_error` is an unsupported-curve-class failure →
///    invoke the Python `viewer_export` converter to generate the sidecar, then
///    load it. This is the self-heal.
/// 3. Anything else (sidecar missing and the decode error is not recoverable, or
///    the converter is unavailable/fails) → return the existing rejection
///    message so the caller keeps the current coils.
///
/// The self-heal is strictly best-effort: every converter failure mode falls
/// back to the same fail-closed reject the viewer used before, so the floor is
/// unchanged.
#[cfg(not(target_arch = "wasm32"))]
fn load_or_heal_raw_simsopt_sidecar(
    raw_path: &Path,
    decode_error: &BoozerDecodeError,
    load: &mut DesignLoadParams,
) -> Result<(), String> {
    let sidecar_path = viewer_sidecar_path(raw_path);
    if sidecar_path.exists() {
        return load_existing_viewer_sidecar(raw_path, &sidecar_path, load);
    }

    // Self-heal only the one outcome the converter can fix: an unsupported curve
    // class. A malformed input or a non-banana graph would fail the converter the
    // same way, so those stay hard rejects (fail-closed floor preserved).
    if !decode_error.is_unsupported_curve_class() {
        return Err(raw_simsopt_sidecar_missing_message(raw_path, &sidecar_path));
    }

    // NOTE: this converter call is synchronous on the schedule thread. It is
    // bounded by `CONVERTER_TIMEOUT` so a hung interpreter can never freeze the
    // UI indefinitely; a typical export returns in seconds. A "generating…"
    // status line would only matter under a future off-thread refactor (the
    // file-acquisition channel pattern) — synchronously it would be overwritten
    // by the success/reject status in the same frame before any repaint, so the
    // `info!` log is the honest in-flight signal for now.
    info!(
        "self-healing viewer sidecar for '{}' via banana_opt.viewer_export ({decode_error})",
        raw_path.display()
    );
    run_viewer_export_converter(raw_path, &sidecar_path).map_err(|err| {
        format!(
            "JSON load rejected for '{}': viewer sidecar self-heal failed ({err}); keeping current coils",
            source_name_for_path(raw_path)
        )
    })?;
    if !sidecar_path.exists() {
        return Err(format!(
            "JSON load rejected for '{}': converter reported success but wrote no sidecar '{}'; keeping current coils",
            source_name_for_path(raw_path),
            source_name_for_path(&sidecar_path)
        ));
    }
    info!(
        "self-healed viewer sidecar '{}' for raw Simsopt JSON '{}'",
        sidecar_path.display(),
        raw_path.display()
    );
    load_existing_viewer_sidecar(raw_path, &sidecar_path, load)
}

/// Read, parse, and apply an existing `<stem>.viewer.json` sidecar. The caller
/// guarantees the file exists; this is the shared tail of both the
/// already-present and the just-self-healed sidecar paths (SSOT for sidecar
/// ingest).
#[cfg(not(target_arch = "wasm32"))]
fn load_existing_viewer_sidecar(
    raw_path: &Path,
    sidecar_path: &Path,
    load: &mut DesignLoadParams,
) -> Result<(), String> {
    // `read_design_path` already includes the path; only append the keep-current policy.
    let sidecar_text =
        read_design_path(sidecar_path).map_err(|err| format!("{err}; keeping current coils"))?;
    let sidecar_name = source_name_for_path(sidecar_path);
    let artifact = parse_boozer_render_artifact(&sidecar_text).map_err(|err| {
        format!(
            "JSON load rejected for '{}': viewer sidecar '{}' is invalid: {err}; keeping current coils",
            source_name_for_path(raw_path),
            sidecar_name
        )
    })?;
    // Persist the path the user actually loaded (the raw source). On the next launch
    // the sidecar still sits beside it, so the replay re-resolves it without re-running
    // the converter.
    apply_render_artifact(&sidecar_name, artifact, load, Some(raw_path))?;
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

/// Load a raw EQDSK equilibrium through an already-generated LCFS viewer sidecar.
/// This makes `.eqdsk` an explicit file type without running conversion work on the
/// Bevy schedule thread: if `<stem>.viewer.json` exists, load it; otherwise return a
/// conversion-required error and leave the current scene untouched.
#[cfg(not(target_arch = "wasm32"))]
fn load_eqdsk_sidecar(eqdsk_path: &Path, load: &mut DesignLoadParams) -> Result<(), String> {
    let sidecar_path = viewer_sidecar_path(eqdsk_path);
    if sidecar_path.exists() {
        return load_existing_viewer_sidecar(eqdsk_path, &sidecar_path, load);
    }

    Err(eqdsk_sidecar_missing_message(eqdsk_path, &sidecar_path))
}

#[cfg(not(target_arch = "wasm32"))]
fn eqdsk_sidecar_missing_message(eqdsk_path: &Path, sidecar_path: &Path) -> String {
    format!(
        "EQDSK load rejected for '{}': EQDSK must be converted to viewer sidecar '{}' first; run tools/eqdsk_lcfs_to_viewer_artifact.py, then drop the raw file again or drop the sidecar; keeping current coils",
        source_name_for_path(eqdsk_path),
        source_name_for_path(sidecar_path)
    )
}

// ── Self-heal converter: `banana_opt.viewer_export` invocation (native only) ──
//
// These mirror `autoresearch/scripts/audit_hardware_contacts.py`
// (`CONVERTER_REPO` / `CONVERTER_PYTHON` / `CONVERTER_CWD` /
// `CONVERTER_PYTHONPATH`) so the viewer self-heal produces the *same* sidecar the
// auditor and the rest of the pipeline already trust. The repo root and python
// are env-overridable infrastructure config — never an un-overridable hardcoded
// absolute path — but default to the canonical conda env so the common case
// needs no setup.

/// Env var overriding the conda python that runs the converter. Default:
/// [`DEFAULT_CONVERTER_PYTHON`].
#[cfg(not(target_arch = "wasm32"))]
const CONVERTER_PYTHON_ENV: &str = "HBT_VIEWER_CONVERTER_PYTHON";
/// Env var overriding the `simsopt-surrogate` repo root that supplies
/// `banana_opt` (sets both `cwd` and `PYTHONPATH`). Default:
/// [`DEFAULT_CONVERTER_REPO`].
#[cfg(not(target_arch = "wasm32"))]
const CONVERTER_REPO_ENV: &str = "HBT_VIEWER_CONVERTER_REPO";
/// Default conda python interpreter (the env's `python3.11`).
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_CONVERTER_PYTHON: &str =
    "/Users/suhjungdae/code/columbia/simsopt-surrogate/.conda-env/bin/python3.11";
/// Default `simsopt-surrogate` repo root.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_CONVERTER_REPO: &str = "/Users/suhjungdae/code/columbia/simsopt-surrogate";
/// How long to wait for the converter before giving up and falling back to the
/// reject. A finite-build export is seconds; this bound only guards against a
/// pathologically hung interpreter so the UI never blocks indefinitely.
#[cfg(not(target_arch = "wasm32"))]
const CONVERTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// The resolved `viewer_export` invocation: program, args, working directory, and
/// `PYTHONPATH`. Split out as a pure function so the command construction is
/// unit-tested without spawning a process and stays a faithful mirror of the
/// Python auditor's invocation.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewerConverterCommand {
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    pythonpath: String,
}

#[cfg(not(target_arch = "wasm32"))]
fn viewer_converter_command(raw_path: &Path, sidecar_path: &Path) -> ViewerConverterCommand {
    let program = std::env::var_os(CONVERTER_PYTHON_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONVERTER_PYTHON));
    let repo = std::env::var_os(CONVERTER_REPO_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONVERTER_REPO));
    ViewerConverterCommand {
        program,
        args: vec![
            "-m".to_string(),
            "banana_opt.viewer_export".to_string(),
            "--input".to_string(),
            raw_path.to_string_lossy().into_owned(),
            "--output".to_string(),
            sidecar_path.to_string_lossy().into_owned(),
            "--overwrite".to_string(),
        ],
        // Mirror `CONVERTER_CWD` (examples/single_stage_optimization, where
        // `banana_opt` lives) and `CONVERTER_PYTHONPATH` (".:<repo>/src").
        cwd: repo.join("examples").join("single_stage_optimization"),
        pythonpath: format!(".:{}", repo.join("src").display()),
    }
}

/// Run the `viewer_export` converter to generate `sidecar_path` from `raw_path`.
/// Best-effort: any failure (missing python, non-zero exit, timeout, spawn
/// error) returns `Err(message)` and the caller falls back to the reject. Never
/// panics; the timeout bounds a hung interpreter so the UI cannot freeze
/// indefinitely.
#[cfg(not(target_arch = "wasm32"))]
fn run_viewer_export_converter(raw_path: &Path, sidecar_path: &Path) -> Result<(), String> {
    let command = viewer_converter_command(raw_path, sidecar_path);
    if !command.program.exists() {
        return Err(format!(
            "converter python not found at '{}' (set {CONVERTER_PYTHON_ENV} to override)",
            command.program.display()
        ));
    }

    let child = std::process::Command::new(&command.program)
        .args(&command.args)
        .current_dir(&command.cwd)
        .env("PYTHONPATH", &command.pythonpath)
        .stdin(std::process::Stdio::null())
        // stdout is never read (success returns Ok; only stderr is consumed, on failure), so
        // null it: a piped-but-undrained stdout could fill its OS buffer mid-run and deadlock
        // the poll-wait loop below until the timeout. stderr stays piped — bounded converter
        // error text, drained after exit.
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| {
            format!(
                "could not launch converter '{}': {err}",
                command.program.display()
            )
        })?;

    wait_for_converter(child, "viewer_export", CONVERTER_TIMEOUT)
}

#[cfg(not(target_arch = "wasm32"))]
fn wait_for_converter(
    mut child: std::process::Child,
    label: &str,
    timeout: std::time::Duration,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let stderr = child
                    .stderr
                    .take()
                    .and_then(|mut pipe| {
                        use std::io::Read;
                        let mut buf = String::new();
                        pipe.read_to_string(&mut buf).ok().map(|_| buf)
                    })
                    .unwrap_or_default();
                return Err(format!("{label} exited with {status}: {}", stderr.trim()));
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{label} timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(err) => return Err(format!("waiting on {label} failed: {err}")),
        }
    }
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
        generated
            .entities
            .push(DynamicGeneratedMesh { entity, design_id });
    }
    Ok(())
}

fn spawn_flux_surfaces(
    commands: &mut Commands,
    root: &Query<Entity, With<MachineRoot>>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    generated: &mut DynamicGeneratedCoils,
    design_id: LoadedDesignId,
    artifact: &BoozerRenderArtifact,
) -> Result<(), String> {
    if artifact.flux_surfaces.is_empty() {
        return Ok(());
    }
    let root = root
        .single()
        .map_err(|_| "could not attach flux surfaces: MachineRoot missing".to_string())?;
    for (surface_index, surface) in artifact.flux_surfaces.iter().enumerate() {
        let handle = meshes.add(to_bevy_mesh(surface.to_geom_mesh()));
        let material = materials.add(flux_surface_material(
            0.34,
            &artifact.source.contract_family,
        ));
        let entity = commands
            .spawn((
                Mesh3d(handle),
                MeshMaterial3d(material),
                LoadedDesignEntityTag { design_id },
                FluxSurfaceTag {
                    design_id,
                    surface_index,
                    volume_label: surface.volume_label,
                },
                PartLabel(surface.id.clone()),
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        generated
            .entities
            .push(DynamicGeneratedMesh { entity, design_id });
    }
    Ok(())
}

fn flux_surface_material(opacity: f32, source_family: &str) -> ClipMaterial {
    clip_material(StandardMaterial {
        base_color: flux_surface_color(source_family).with_alpha(opacity),
        metallic: 0.08,
        perceptual_roughness: 0.42,
        alpha_mode: AlphaMode::Blend,
        double_sided: true,
        cull_mode: None,
        ..default()
    })
}

fn flux_surface_color(source_family: &str) -> Color {
    match source_family {
        "hbt_ep_eqdsk_equilibrium" => Color::srgb_u8(0x00, 0x72, 0xB2),
        _ => Color::srgb_u8(0x58, 0xd6, 0xa2),
    }
}

fn clear_generated_meshes(commands: &mut Commands, generated: &mut DynamicGeneratedCoils) {
    for mesh in generated.entities.drain(..) {
        commands.entity(mesh.entity).despawn();
    }
}

/// Rebuild the active dataset (`AppParams` + `Coils`) from the currently visible
/// loaded designs and signal the change. The single source of truth for "the visible
/// design set changed" — every lifecycle action that adds or hides a design routes
/// through it. Emits no `CoilsChanged` when the recomputed visible set is identical,
/// so re-applying it never forces a spurious re-audit. (Callers pass `ResMut` derefs,
/// which mark `AppParams`/`Coils` changed either way; the audit is message-gated, so
/// it does not re-run.) A change the visible set alone cannot show — a design leaving
/// the list — needs [`apply_dataset_after_design_removal`] instead.
pub(crate) fn apply_visible_dataset(
    loaded_jsons: &LoadedJsonDesigns,
    app_params: &mut AppParams,
    coils: &mut Coils,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    if recompute_visible_dataset(loaded_jsons, app_params, coils) {
        coils_changed.write(CoilsChanged);
    }
}

/// [`apply_visible_dataset`] for a design that has just left [`LoadedJsonDesigns`]:
/// recompute the same way, but always signal. A removal is observable to the display
/// even when the visible coil set is byte-identical, because `display_coils` meshes
/// HIDDEN designs too and `coils::rebuild_coils` — the only thing that despawns a
/// coil entity — runs solely on `CoilsChanged`. Without the signal, removing a hidden
/// design leaves its coils in the scene with no list row left to control them.
fn apply_dataset_after_design_removal(
    loaded_jsons: &LoadedJsonDesigns,
    app_params: &mut AppParams,
    coils: &mut Coils,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    recompute_visible_dataset(loaded_jsons, app_params, coils);
    coils_changed.write(CoilsChanged);
}

/// Recompute `AppParams` + `Coils` from the visible designs, reporting whether the
/// visible dataset actually moved. The shared half of the two apply paths, which
/// differ only in when they announce the change.
fn recompute_visible_dataset(
    loaded_jsons: &LoadedJsonDesigns,
    app_params: &mut AppParams,
    coils: &mut Coils,
) -> bool {
    let params = loaded_jsons.active_params();
    let visible_coils = loaded_jsons.visible_coils();
    if params == app_params.0 && visible_coils == coils.0 {
        return false;
    }
    app_params.0 = params;
    coils.0 = visible_coils;
    true
}

/// Apply per-record "Remove" requests: drop each design from [`LoadedJsonDesigns`],
/// despawn its generated-solid overlays, and rebuild the visible dataset. A design's
/// centerline tubes/frames are owned by the coils plugin and rebuild from the
/// recomputed coil set, so they need no explicit despawn here — which holds only
/// because the rebuild is announced on every real removal, hidden designs included
/// (see [`apply_dataset_after_design_removal`]). When the last design is
/// removed the HUD returns to the bundled boot state so the analysis pipeline stops
/// and the honest empty state shows; otherwise it tracks the most recently loaded
/// design that still exists.
fn apply_remove_requests(
    mut requests: MessageReader<RemoveDesignRequest>,
    mut load: DesignLoadParams,
) {
    let mut removed_any = false;
    for RemoveDesignRequest(id) in requests.read().copied() {
        if load.loaded_jsons.remove(id).is_none() {
            continue;
        }
        let doomed: Vec<Entity> = load
            .generated
            .entities
            .iter()
            .filter(|mesh| mesh.design_id == id)
            .map(|mesh| mesh.entity)
            .collect();
        load.generated.entities.retain(|mesh| mesh.design_id != id);
        for entity in doomed {
            load.commands.entity(entity).despawn();
        }
        removed_any = true;
    }
    if !removed_any {
        return;
    }

    if load.loaded_jsons.is_empty() {
        // Removing the last design returns to the exact boot state: the bundled sample
        // reference scene + default HUD, so "empty design list" shows the same thing
        // whether reached at launch or by removal (and the analysis pipeline idles).
        let (params, coils) = crate::state::bundled_dataset();
        *load.loaded_design = LoadedDesignInfo::bundled_default(coils.len());
        load.app_params.0 = params;
        load.coils.0 = coils;
        load.coils_changed.write(CoilsChanged);
    } else {
        // The HUD tracks the most recently loaded design that still exists.
        if let Some(last) = load.loaded_jsons.designs.last() {
            *load.loaded_design = last.info.clone();
        }
        apply_dataset_after_design_removal(
            &load.loaded_jsons,
            &mut load.app_params,
            &mut load.coils,
            &mut load.coils_changed,
        );
    }
}

/// Mirror each loaded design's `visible` flag onto its generated-solid scene entities'
/// `Visibility`. The single owner of design-entity visibility: the toggle and session
/// restore only flip the flag in [`LoadedJsonDesigns`]; this projects it onto the
/// overlays. Runs when the design set changes or a freshly spawned design entity
/// appears — the overlay spawns land a frame after the load lands, so the resource
/// change-tick alone would miss them (the same `Added<…>` trigger the coils plugin
/// uses for its freshly rebuilt coils).
fn sync_design_entity_visibility(
    loaded_jsons: Res<LoadedJsonDesigns>,
    fresh: Query<(), Added<LoadedDesignEntityTag>>,
    mut tagged: Query<(
        &LoadedDesignEntityTag,
        Option<&FluxSurfaceTag>,
        &mut Visibility,
    )>,
) {
    if !loaded_jsons.is_changed() && fresh.is_empty() {
        return;
    }
    for (tag, surface, mut visibility) in tagged.iter_mut() {
        let design_visible = loaded_jsons
            .designs
            .iter()
            .find(|design| design.id == tag.design_id)
            .is_some_and(|design| design.visible);
        let surface_visible = surface.is_none_or(|surface| {
            loaded_jsons
                .flux_surface_control(surface.design_id, surface.surface_index)
                .is_some_and(|control| control.visible)
        });
        let visible = design_visible && surface_visible;
        let want = if visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if *visibility != want {
            *visibility = want;
        }
    }
}

fn sync_flux_surface_materials(
    loaded_jsons: Res<LoadedJsonDesigns>,
    fresh: Query<(), Added<FluxSurfaceTag>>,
    surfaces: Query<(&FluxSurfaceTag, &MeshMaterial3d<ClipMaterial>)>,
    mut materials: ResMut<Assets<ClipMaterial>>,
) {
    if !loaded_jsons.is_changed() && fresh.is_empty() {
        return;
    }
    for (surface, handle) in &surfaces {
        let Some(control) =
            loaded_jsons.flux_surface_control(surface.design_id, surface.surface_index)
        else {
            continue;
        };
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        material.base.base_color = material.base.base_color.with_alpha(control.opacity);
        material.base.alpha_mode = AlphaMode::Blend;
        material.base.double_sided = true;
        material.base.cull_mode = None;
    }
}

/// Replay the saved session once, on the first frame [`MachineRoot`] exists (the
/// generated-solid overlays parent under it). Each remembered design is re-loaded
/// through the normal [`load_design_text`] ingest path, then marked hidden if it was
/// hidden when saved. Sources that have moved or been deleted are skipped and pruned
/// from the manifest; a design whose load is rejected is likewise dropped. The replay
/// is synchronous on the boot frame. Viewer artifacts and sidecar-backed EQDSK
/// loads decode in-process; raw Simsopt fallback may invoke its bounded
/// `viewer_export` self-heal path.
#[cfg(not(target_arch = "wasm32"))]
fn restore_session(mut session: ResMut<SessionState>, mut load: DesignLoadParams) {
    if session.restored {
        return;
    }
    // Wait for the scene root the overlays attach to; retried next frame until present.
    if load.root.single().is_err() {
        return;
    }
    session.restored = true;

    let Some(path) = crate::session::session_file_path() else {
        return; // persistence disabled (HBT_VIEWER_SESSION_PATH="")
    };
    let manifest = crate::session::read_manifest(&path);
    if manifest.designs.is_empty() {
        return;
    }

    let mut restored = 0usize;
    for entry in &manifest.designs {
        let mut files = Vec::new();
        let mut read_failed = false;
        for source_path in entry.source_paths() {
            match read_dropped_design_file(&source_path) {
                Ok(file) => files.push(file),
                Err(message) => {
                    warn!(
                        "skipping restored design '{}': {message}",
                        entry.path.display()
                    );
                    read_failed = true;
                    break;
                }
            }
        }
        if read_failed {
            continue;
        }
        let before = load.loaded_jsons.designs.len();
        match files.as_slice() {
            [file] => load_design_text(&file.source_name, Some(&file.path), &file.text, &mut load),
            [_first, ..] => {
                if !try_load_nested_flux_surface_drop(&files, &mut load) {
                    warn!(
                        "skipping restored nested design '{}': source files no longer decode as one flux-surface set",
                        entry.path.display()
                    );
                    continue;
                }
            }
            [] => continue,
        }
        // A rejected load adds no design; only the one that actually landed (pushed at
        // the tail) carries the saved visibility.
        if load.loaded_jsons.designs.len() == before + 1 {
            restored += 1;
            if !entry.visible {
                let id = load.loaded_jsons.designs[before].id;
                load.loaded_jsons.set_visible(id, false);
            }
        }
    }

    // Each load recomputed the dataset with its design visible; reapply once so designs
    // restored as hidden drop out of the coil set (their overlays follow via
    // `sync_design_entity_visibility`). Skip when nothing landed so the bundled boot
    // scene's coils survive.
    if restored > 0 {
        apply_visible_dataset(
            &load.loaded_jsons,
            &mut load.app_params,
            &mut load.coils,
            &mut load.coils_changed,
        );
    }

    // Prune dead/rejected entries by rewriting from what actually loaded. A failed
    // prune (already logged) is harmless: the stale entries are skipped again on the
    // next launch, and `persist_session` rewrites the file on the next real change.
    let _ = crate::session::write_manifest(
        &path,
        &crate::session::SessionManifest::from_designs(&load.loaded_jsons.designs),
    );
    info!(
        "restored {restored}/{} design(s) from session '{}'",
        manifest.designs.len(),
        path.display()
    );
}

/// Save the loaded-design set after [`restore_session`] has run, writing only when
/// the recomputed manifest differs from the last one actually written. Waiting on
/// `session.restored` keeps the empty boot state from clobbering the saved manifest
/// before the replay has put those designs back. `is_changed()` on
/// [`LoadedJsonDesigns`] fires on any `DerefMut` touch — including ones from a caller
/// that mutates unrelated state every frame (e.g. a UI slider) — so gating on it alone
/// rewrote the unchanged file every such frame; the baseline seeds from disk, and only
/// a write that actually landed advances it, so a failed write is retried next frame
/// instead of being remembered as done.
#[cfg(not(target_arch = "wasm32"))]
fn persist_session(
    session: Res<SessionState>,
    loaded_jsons: Res<LoadedJsonDesigns>,
    mut last_written: Local<Option<crate::session::SessionManifest>>,
) {
    if !session.restored || !loaded_jsons.is_changed() {
        return;
    }
    let Some(path) = crate::session::session_file_path() else {
        return;
    };
    let manifest = crate::session::SessionManifest::from_designs(&loaded_jsons.designs);
    let baseline = last_written.get_or_insert_with(|| crate::session::read_manifest(&path));
    if *baseline == manifest {
        return;
    }
    if crate::session::write_manifest(&path, &manifest) {
        *last_written = Some(manifest);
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
        mesh_triangle_count: artifact.mesh_triangle_count()
            + artifact.flux_surface_triangle_count(),
        contract_family: Some(artifact.source.contract_family.clone()),
        source_object_class: Some(artifact.source.source_object_class.clone()),
        conversion_mode: Some(artifact.source.conversion_mode.clone()),
        mounting_layout: artifact.source.mounting_layout.clone(),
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
        retention_worst: artifact.source.retention_worst,
        forces: artifact.source.forces.clone(),
    }
}

fn flux_surface_load_warning(artifact: &BoozerRenderArtifact) -> Option<String> {
    let surfaces = &artifact.flux_surfaces;
    if surfaces.len() < 2 {
        return None;
    }
    if surfaces
        .iter()
        .any(|surface| surface.volume_label.is_none())
    {
        return Some(format!(
            "{} flux surfaces loaded without complete target labels; preserving load order",
            surfaces.len()
        ));
    }
    if !flux_surface_extents_are_monotone(surfaces) {
        return Some(format!(
            "{} flux surfaces loaded, but the coarse nesting-radius check is not monotone",
            surfaces.len()
        ));
    }
    None
}

fn flux_surface_extents_are_monotone(surfaces: &[FluxSurfaceMesh]) -> bool {
    let mut previous_radius = None;
    for surface in surfaces {
        let radius = mean_surface_radius_m(surface);
        if previous_radius.is_some_and(|previous| radius + 1e-6 < previous) {
            return false;
        }
        previous_radius = Some(radius);
    }
    true
}

fn mean_surface_radius_m(surface: &FluxSurfaceMesh) -> f64 {
    let count = surface.positions.len() as f64;
    let centroid = surface.positions.iter().fold([0.0; 3], |mut sum, point| {
        for d in 0..3 {
            sum[d] += f64::from(point[d]);
        }
        sum
    });
    let centroid = centroid.map(|coord| coord / count);
    surface
        .positions
        .iter()
        .map(|point| {
            let dx = f64::from(point[0]) - centroid[0];
            let dy = f64::from(point[1]) - centroid[1];
            let dz = f64::from(point[2]) - centroid[2];
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .sum::<f64>()
        / count
}

#[cfg(not(target_arch = "wasm32"))]
fn source_name_for_path(path: &std::path::Path) -> String {
    // Lossy so Windows non-UTF8 file names still keep their extension for kind
    // inference (strict UTF-8 would fall back to "design file" and mis-route).
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "design file".to_string())
}

fn infer_file_kind(source_name: &str, text: &str) -> DesignFileKind {
    if is_umbilic_frame_table(source_name, text) {
        return DesignFileKind::UmbilicTxt;
    }
    let lower = source_name.to_ascii_lowercase();
    if lower.ends_with(".eqdsk") {
        return DesignFileKind::Eqdsk;
    }
    if lower.ends_with(".json") || text.trim_start().starts_with(['{', '[']) {
        DesignFileKind::RenderArtifactJson
    } else {
        DesignFileKind::Csv
    }
}

/// Whether `text` is an umbilic coil frame table. Matches on the column-naming
/// comment header (`# posx … binormz`), or, as a headerless fallback, a `.txt`
/// whose first data row is twelve whitespace-separated finite numbers. Both gates
/// avoid CSV coil files, which are comma-delimited and never name those columns, so
/// the existing CSV/JSON routing is untouched.
fn is_umbilic_frame_table(source_name: &str, text: &str) -> bool {
    let header_names_frame_columns = text.lines().take(8).any(|line| {
        let line = line.trim();
        line.starts_with('#') && line.contains("posx") && line.contains("binorm")
    });
    if header_names_frame_columns {
        return true;
    }

    if !source_name.to_ascii_lowercase().ends_with(".txt") {
        return false;
    }
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .is_some_and(|first_data_row| {
            let cells: Vec<&str> = first_data_row.split_whitespace().collect();
            cells.len() >= 12
                && cells[..12]
                    .iter()
                    .all(|cell| cell.parse::<f64>().is_ok_and(f64::is_finite))
        })
}

fn mark_loaded(message: &str, load_status: &mut DesignLoadStatus) {
    load_status.severity = DesignLoadSeverity::Info;
    load_status.message = Some(message.to_string());
}

fn mark_loaded_warning(message: &str, load_status: &mut DesignLoadStatus) {
    load_status.severity = DesignLoadSeverity::Warning;
    load_status.message = Some(message.to_string());
    warn!("{message}");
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
    use std::sync::Mutex;

    use super::*;
    use hbt_clearance_core::{Coil, CoilSet, Params};

    const BOOZER_ARTIFACT: &str =
        include_str!("../../core/tests/fixtures/boozer_render_artifact.json");
    const RAW_BANANA_JSON: &str =
        include_str!("../../core/tests/fixtures/boozer_raw_edge_m13.json");
    static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
    /// Serializes the process-global `CONVERTER_*` env mutation across the two
    /// tests that exercise it, so parallel test execution cannot interleave one
    /// test's override with another's read.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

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
    fn decode_design_bytes_strips_utf8_bom() {
        // Windows Notepad / some exporters prefix UTF-8 with EF BB BF.
        let with_bom = b"\xEF\xBB\xBF{\"coils\":[]}";
        assert_eq!(
            decode_design_bytes(with_bom.to_vec()).unwrap(),
            "{\"coils\":[]}"
        );
        assert_eq!(decode_design_bytes(b"plain".to_vec()).unwrap(), "plain");
    }

    #[test]
    fn source_name_keeps_extension_for_kind_inference() {
        // Use host-native separators so Path::file_name works on Linux CI and Windows.
        let win_style = std::path::PathBuf::from("C:")
            .join("Users")
            .join("x")
            .join("banana_01.json");
        assert_eq!(source_name_for_path(&win_style), "banana_01.json");
        assert_eq!(
            source_name_for_path(std::path::Path::new("/tmp/umbilic_coil.txt")),
            "umbilic_coil.txt"
        );
        assert_eq!(
            infer_file_kind("banana_01.json", "{ }"),
            DesignFileKind::RenderArtifactJson
        );
    }

    #[test]
    fn dropped_viewer_artifact_loads_coils_and_generated_meshes() {
        let artifact_text = BOOZER_ARTIFACT.replacen(
            "\"conversion_mode\": \"generated_solid\",",
            "\"conversion_mode\": \"generated_solid\",\n    \"mounting_layout\": \"hbt_ep_banana_tip_v1\",",
            1,
        );
        let artifact_path = write_temp_design(&artifact_text);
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
        assert!(loaded_design.supports_banana_tip_mounting());
        // Back-compat: an artifact whose source omits `retention_worst`/`forces`
        // loads with neither (the `#[serde(default)]` fields), never a parse failure.
        assert_eq!(loaded_design.retention_worst, None);
        assert_eq!(loaded_design.forces, None);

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
    fn viewer_artifact_threads_retention_to_loaded_design() {
        // A producer-emitted `retention_worst` on the source block flows to the
        // loaded design's `retention_worst` (the value the retention badge reads).
        let artifact_text = BOOZER_ARTIFACT.replacen(
            "\"conversion_mode\": \"generated_solid\",",
            "\"conversion_mode\": \"generated_solid\",\n    \"retention_worst\": 0.9976,",
            1,
        );
        let artifact_path = write_temp_design(&artifact_text);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: artifact_path.clone(),
        });
        app.update();

        assert_eq!(
            app.world().resource::<LoadedDesignInfo>().retention_worst,
            Some(0.9976)
        );

        std::fs::remove_file(artifact_path).expect("temporary drop fixture should be removable");
    }

    #[test]
    fn viewer_artifact_threads_forces_to_loaded_design() {
        // A producer-emitted `forces` block on the source flows to the loaded
        // design's `forces` (the values the force arrows read), pairing key intact.
        let forces_json = (0..10)
            .map(|i| format!("{{\"coil\": {i}, \"net_force_n\": [{i}.0, 0.0, 0.0]}}"))
            .collect::<Vec<_>>()
            .join(", ");
        let artifact_text = BOOZER_ARTIFACT.replacen(
            "\"conversion_mode\": \"generated_solid\",",
            &format!("\"conversion_mode\": \"generated_solid\",\n    \"forces\": [{forces_json}],"),
            1,
        );
        let artifact_path = write_temp_design(&artifact_text);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: artifact_path.clone(),
        });
        app.update();

        let forces = app
            .world()
            .resource::<LoadedDesignInfo>()
            .forces
            .clone()
            .expect("forces threaded onto the loaded design");
        assert_eq!(forces.len(), 10);
        assert_eq!(
            forces.iter().find(|f| f.coil == 4).unwrap().net_force_n,
            [4.0, 0.0, 0.0]
        );

        std::fs::remove_file(artifact_path).expect("temporary drop fixture should be removable");
    }

    #[test]
    fn csv_mounting_capability_reaches_the_overlay() {
        let eligible_path = write_temp_csv(&mounting_csv(true));
        let mut eligible = drop_test_app();
        eligible.add_plugins(crate::mounting::MountingPlugin);
        let window = eligible.world_mut().spawn_empty().id();
        eligible
            .world_mut()
            .write_message(FileDragAndDrop::DroppedFile {
                window,
                path_buf: eligible_path.clone(),
            });
        eligible.update();
        eligible.update();

        assert!(eligible
            .world()
            .resource::<LoadedDesignInfo>()
            .supports_banana_tip_mounting());
        let world = eligible.world_mut();
        let mut meshes = world.query::<&Mesh3d>();
        assert_eq!(
            meshes.iter(world).count(),
            10,
            "typed CSV provenance must reach the observable mounting overlay"
        );

        let unrelated_path = write_temp_csv(&mounting_csv(false));
        let mut unrelated = drop_test_app();
        unrelated.add_plugins(crate::mounting::MountingPlugin);
        let window = unrelated.world_mut().spawn_empty().id();
        unrelated
            .world_mut()
            .write_message(FileDragAndDrop::DroppedFile {
                window,
                path_buf: unrelated_path.clone(),
            });
        unrelated.update();
        unrelated.update();

        assert!(!unrelated
            .world()
            .resource::<LoadedDesignInfo>()
            .supports_banana_tip_mounting());
        let world = unrelated.world_mut();
        let mut meshes = world.query::<&Mesh3d>();
        assert_eq!(
            meshes.iter(world).count(),
            0,
            "the same canonical ten-coil CSV without typed provenance stays unmounted"
        );

        std::fs::remove_file(eligible_path).expect("eligible CSV fixture should be removable");
        std::fs::remove_file(unrelated_path).expect("unrelated CSV fixture should be removable");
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

    /// A dropped umbilic coil frame table loads through the shared artifact path as a
    /// single frame-carrying coil — the supplied design frame survives into the
    /// `Coils` resource so the As-built pack and the clearance engine sweep it.
    #[test]
    fn dropped_umbilic_txt_loads_one_frame_carrying_coil() {
        const UMBILIC_TXT: &str = "\
# posx posy posz tanx tany tanz normx normy normz binormx binormy binormz
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
0.0 -1.0 0.0  1.0 0.0 0.0  0.0 -1.0 0.0  0.0 0.0 1.0
";
        let txt_path = write_temp_umbilic_txt(UMBILIC_TXT);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: txt_path.clone(),
        });
        app.update();

        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 1);
        let coils = &app.world().resource::<Coils>().0;
        assert_eq!(coils.len(), 1);
        let coil = coils.iter().next().expect("one umbilic coil loaded");
        let frames = coil
            .frames
            .as_ref()
            .expect("umbilic coil retains its supplied frame through ingest");
        assert_eq!(
            frames.len(),
            coil.points.len(),
            "one frame per centerline point"
        );

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);

        std::fs::remove_file(txt_path).expect("temporary umbilic fixture should be removable");
    }

    /// The self-describing umbilic format — a multi-comment preamble plus a
    /// `#UMBILIC_SECTION` header, as the real candidate files ship — must both route
    /// through `is_umbilic_frame_table` and carry its decoded cross-section all the way
    /// into the `Coils` resource. Guards the per-coil-section path end to end (the
    /// older fixture above only covers the single-line header without a section).
    #[test]
    fn dropped_self_describing_umbilic_txt_carries_its_section() {
        const UMBILIC_TXT: &str = "\
# Umbilic coil — SELF-DESCRIBING geometry (HBT-EP)
# frame columns (metres): posx posy posz  tanx tany tanz  normx normy normz  binormx binormy binormz
#UMBILIC_SECTION jacket_w_mm=24.0 jacket_d_mm=7.0 wire_layout=single_layer wire_count=5 wire_count_provisional=true
# posx posy posz tanx tany tanz normx normy normz binormx binormy binormz
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
0.0 -1.0 0.0  1.0 0.0 0.0  0.0 -1.0 0.0  0.0 0.0 1.0
";
        let txt_path = write_temp_umbilic_txt(UMBILIC_TXT);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: txt_path.clone(),
        });
        app.update();

        // Loaded at all ⇒ the multi-comment header routed through is_umbilic_frame_table
        // (the column-naming comment sits on line 2, not line 1).
        let coils = &app.world().resource::<Coils>().0;
        assert_eq!(
            coils.len(),
            1,
            "a self-describing umbilic .txt routes to the umbilic loader"
        );
        let coil = coils.iter().next().expect("one umbilic coil loaded");
        let section = coil
            .section
            .expect("the #UMBILIC_SECTION survives ingest into the Coils resource");
        assert!(
            (section.jacket_w_m - 0.024).abs() < 1e-12,
            "24 mm jacket width"
        );
        assert!(
            (section.jacket_d_m - 0.007).abs() < 1e-12,
            "7 mm jacket depth"
        );
        assert_eq!(
            section.wire_layout,
            hbt_clearance_core::WireLayout::SingleLayer
        );
        assert_eq!(section.wire_count, 5);

        std::fs::remove_file(txt_path).expect("temporary umbilic fixture should be removable");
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

    /// A minimal SIMSON graph whose single coil rides an unknown curve class —
    /// exactly what trips the in-process decoder on a finite-build run
    /// (`CurveFilament`). Decode returns `UnsupportedCurveClass`, the one
    /// self-healable outcome, before it ever looks at the current.
    const RAW_UNSUPPORTED_CURVE_JSON: &str = r#"{
        "@class": "SIMSON",
        "simsopt_objs": {
            "BiotSavart1": {
                "@class": "BiotSavart",
                "coils": [{"$type": "ref", "value": "Coil1"}]
            },
            "Coil1": {
                "@class": "Coil",
                "curve": {"$type": "ref", "value": "Curve1"},
                "current": {"$type": "ref", "value": "Current1"}
            },
            "Curve1": {"@class": "CurveFilament"},
            "Current1": {"@class": "Current", "current": 1000.0}
        }
    }"#;

    #[test]
    fn viewer_converter_command_mirrors_audit_invocation() {
        // The constructed command must byte-match the Python auditor's
        // `_regenerate_legacy_viewer_sidecar` invocation: `python -m
        // banana_opt.viewer_export --input <raw> --output <sidecar> --overwrite`,
        // cwd = <repo>/examples/single_stage_optimization, PYTHONPATH = ".:<repo>/src".
        let raw = Path::new("/runs/x/surf_best_outer_boozer_surface.json");
        let sidecar = Path::new("/runs/x/surf_best_outer_boozer_surface.viewer.json");

        let env_lock = ENV_LOCK.lock().unwrap();
        // Default path (no overrides) — the canonical conda env + repo.
        std::env::remove_var(CONVERTER_PYTHON_ENV);
        std::env::remove_var(CONVERTER_REPO_ENV);
        let cmd = viewer_converter_command(raw, sidecar);
        assert_eq!(cmd.program, PathBuf::from(DEFAULT_CONVERTER_PYTHON));
        assert_eq!(
            cmd.args,
            vec![
                "-m",
                "banana_opt.viewer_export",
                "--input",
                "/runs/x/surf_best_outer_boozer_surface.json",
                "--output",
                "/runs/x/surf_best_outer_boozer_surface.viewer.json",
                "--overwrite",
            ]
        );
        assert_eq!(
            cmd.cwd,
            PathBuf::from(DEFAULT_CONVERTER_REPO)
                .join("examples")
                .join("single_stage_optimization")
        );
        assert_eq!(
            cmd.pythonpath,
            format!(
                ".:{}",
                PathBuf::from(DEFAULT_CONVERTER_REPO).join("src").display()
            )
        );

        // Env overrides retarget the interpreter and the repo (cwd + PYTHONPATH).
        std::env::set_var(CONVERTER_PYTHON_ENV, "/opt/py/bin/python3");
        std::env::set_var(CONVERTER_REPO_ENV, "/elsewhere/simsopt");
        let cmd = viewer_converter_command(raw, sidecar);
        assert_eq!(cmd.program, PathBuf::from("/opt/py/bin/python3"));
        assert_eq!(
            cmd.cwd,
            PathBuf::from("/elsewhere/simsopt/examples/single_stage_optimization")
        );
        assert_eq!(cmd.pythonpath, ".:/elsewhere/simsopt/src");
        std::env::remove_var(CONVERTER_PYTHON_ENV);
        std::env::remove_var(CONVERTER_REPO_ENV);
        drop(env_lock);
    }

    #[test]
    fn unsupported_curve_without_sidecar_falls_back_when_converter_python_missing() {
        // The full self-heal decision + fallback path with NO real subprocess:
        // an unsupported-curve-class decode is classified as self-healable, the
        // self-heal tries the converter, the python is (deliberately) absent, so
        // it falls back to the fail-closed reject and keeps the current coils.
        let raw_path = write_temp_design(RAW_UNSUPPORTED_CURVE_JSON);

        let env_lock = ENV_LOCK.lock().unwrap();
        std::env::set_var(
            CONVERTER_PYTHON_ENV,
            "/nonexistent/hbt-viewer-self-heal-no-python",
        );
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();
        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();
        std::env::remove_var(CONVERTER_PYTHON_ENV);
        drop(env_lock);

        // Fail-closed floor preserved: boot state intact, nothing loaded.
        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(
            loaded_design.source_name,
            crate::state::BUNDLED_DEFAULT_SOURCE_NAME
        );
        assert_eq!(app.world().resource::<Coils>().0.len(), 0);

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Error);
        let message = load_status.message.as_deref().unwrap_or_default();
        assert!(
            message.contains("self-heal failed") && message.contains("keeping current coils"),
            "expected a self-heal fallback reject, got: {message}"
        );
        // No sidecar should have been written next to the source.
        assert!(!viewer_sidecar_path(&raw_path).exists());

        std::fs::remove_file(raw_path).expect("temporary raw fixture should be removable");
    }

    /// End-to-end self-heal against the real conda converter. Ignored by default
    /// (needs the conda env + a multi-second subprocess); run explicitly with
    /// `cargo test -- --ignored self_heals_real`. Copies a finite-build source
    /// AND its sibling `results.json` (which `viewer_export` reads automatically
    /// to partition the filament packs) into a temp dir, drops the raw file, and
    /// asserts the converter generated a sidecar that loads.
    #[test]
    #[ignore = "spawns the real banana_opt.viewer_export converter; run with --ignored"]
    fn dropped_finite_build_json_self_heals_real_converter() {
        let run_dir = Path::new(
            "/Users/suhjungdae/code/columbia/autoresearch/campaigns/balance_pareto_singlestage_2026-06-17/runs/kappared_a130_mscarclen_fresh_2026-06-19/mpol=10-ntor=10-aa60aabf",
        );
        let source = run_dir.join("surf_best_hardware_near_miss_outer_boozer_surface.json");
        if !source.is_file() {
            eprintln!(
                "skipping: finite-build source artifact absent: {}",
                source.display()
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "hbt_viewer_self_heal_{}_{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("temp self-heal dir");
        let raw_path = dir.join("surf_best_hardware_near_miss_outer_boozer_surface.json");
        std::fs::copy(&source, &raw_path).expect("copy finite-build source");
        // The bare viewer_export converter reads a sibling results.json to
        // partition finite-build packs; mirror the in-situ run-dir layout.
        let results_src = run_dir.join("results.json");
        if results_src.is_file() {
            std::fs::copy(&results_src, dir.join("results.json"))
                .expect("copy sibling results.json");
        }
        assert!(
            !viewer_sidecar_path(&raw_path).exists(),
            "must start with no sidecar"
        );

        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();
        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(
            load_status.severity,
            DesignLoadSeverity::Info,
            "self-heal should have loaded; status: {:?}",
            load_status.message
        );
        assert!(
            viewer_sidecar_path(&raw_path).exists(),
            "converter must have written a sidecar"
        );
        assert!(
            !app.world().resource::<Coils>().0.is_empty(),
            "coils should be loaded"
        );

        std::fs::remove_dir_all(&dir).expect("remove temp self-heal dir");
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
            Some("centerline_with_flux_surfaces")
        );
        assert!(
            loaded_design.supports_banana_tip_mounting(),
            "the raw banana producer capability must survive artifact application"
        );

        assert_eq!(app.world().resource::<Coils>().0.len(), 10);
        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1);
        assert_eq!(designs[0].flux_surfaces.len(), 1);
        // The centerline coils still rebuild through the coils plugin, while the
        // decoded Boozer surface is a generated overlay.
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
    }

    #[test]
    fn raw_banana_flux_surface_spawns_syncs_and_despawns_with_design() {
        let raw_path = write_temp_design(RAW_BANANA_JSON);
        let mut app = drop_test_app();
        app.add_message::<RemoveDesignRequest>().add_systems(
            Update,
            (
                sync_design_entity_visibility,
                sync_flux_surface_materials,
                apply_remove_requests,
            ),
        );
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: raw_path.clone(),
        });
        app.update();

        let design_id = app.world().resource::<LoadedJsonDesigns>().designs[0].id;
        let mut surface_query = app.world_mut().query::<(
            Entity,
            &FluxSurfaceTag,
            &MeshMaterial3d<ClipMaterial>,
            &Visibility,
        )>();
        let surfaces: Vec<_> = surface_query
            .iter(app.world())
            .map(|(entity, tag, material, visibility)| {
                (entity, tag.clone(), material.0.clone(), *visibility)
            })
            .collect();
        assert_eq!(surfaces.len(), 1);
        let (surface_entity, surface_tag, material_handle, visibility) = surfaces[0].clone();
        assert_eq!(surface_tag.design_id, design_id);
        assert_eq!(surface_tag.surface_index, 0);
        assert_eq!(visibility, Visibility::Inherited);

        {
            let mut loaded = app.world_mut().resource_mut::<LoadedJsonDesigns>();
            assert!(loaded.set_flux_surface_opacity(design_id, 0, 0.71));
            assert_eq!(
                loaded.toggle_flux_surface_visible(design_id, 0),
                Some(false)
            );
        }
        app.update();

        assert_eq!(
            *app.world()
                .entity(surface_entity)
                .get::<Visibility>()
                .expect("surface entity visibility"),
            Visibility::Hidden
        );
        let material = app
            .world()
            .resource::<Assets<ClipMaterial>>()
            .get(&material_handle)
            .expect("flux surface material exists");
        assert!((material.base.base_color.alpha() - 0.71).abs() < 1e-6);
        assert_eq!(material.base.alpha_mode, AlphaMode::Blend);
        assert!(material.base.double_sided);
        assert_eq!(material.base.cull_mode, None);

        app.world_mut()
            .write_message(RemoveDesignRequest(design_id));
        app.update();

        let mut remaining_surfaces = app.world_mut().query::<&FluxSurfaceTag>();
        assert_eq!(remaining_surfaces.iter(app.world()).count(), 0);
        assert!(app
            .world()
            .resource::<DynamicGeneratedCoils>()
            .entities
            .is_empty());
        assert!(app.world().resource::<LoadedJsonDesigns>().is_empty());

        std::fs::remove_file(raw_path).expect("temporary raw fixture should be removable");
    }

    #[test]
    fn dropped_single_bare_surface_loads_without_biotsavart() {
        let surface_path = write_temp_design(&bare_surface_json_text(1.0));
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: surface_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 0);
        assert_eq!(
            loaded_design.conversion_mode.as_deref(),
            Some("flux_surface_only")
        );
        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 1);
        assert_eq!(
            app.world().resource::<LoadedJsonDesigns>().designs[0]
                .flux_surfaces
                .len(),
            1
        );
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            1
        );
        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);

        std::fs::remove_file(surface_path).expect("surface temporary fixture should be removable");
    }

    #[test]
    fn dropped_eqdsk_lcfs_artifact_loads_surface_only_plasma_design() {
        let artifact_path = write_temp_design(&eqdsk_lcfs_artifact_text());
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: artifact_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 0);
        assert_eq!(
            loaded_design.contract_family.as_deref(),
            Some("hbt_ep_eqdsk_equilibrium")
        );
        assert_eq!(
            loaded_design.source_object_class.as_deref(),
            Some("EQDSKLCFS")
        );
        assert_eq!(
            loaded_design.conversion_mode.as_deref(),
            Some("flux_surface_only")
        );

        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1);
        assert_eq!(designs[0].flux_surfaces.len(), 1);
        assert_eq!(app.world().resource::<Coils>().0.len(), 0);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            1
        );

        let surface_entity = app.world().resource::<DynamicGeneratedCoils>().entities[0].entity;
        let material_handle = app
            .world()
            .entity(surface_entity)
            .get::<MeshMaterial3d<ClipMaterial>>()
            .expect("LCFS surface has a material")
            .0
            .clone();
        let material = app
            .world()
            .resource::<Assets<ClipMaterial>>()
            .get(&material_handle)
            .expect("LCFS material exists");
        assert_eq!(
            material.base.base_color,
            flux_surface_color("hbt_ep_eqdsk_equilibrium").with_alpha(0.34)
        );

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);

        std::fs::remove_file(artifact_path).expect("EQDSK artifact fixture should be removable");
    }

    #[test]
    fn dropped_eqdsk_loads_existing_viewer_sidecar() {
        let eqdsk_path = write_temp_eqdsk("SYNTHETIC EQDSK 3 2\n");
        let sidecar_path = viewer_sidecar_path(&eqdsk_path);
        std::fs::write(&sidecar_path, eqdsk_lcfs_artifact_text())
            .expect("temporary EQDSK sidecar fixture should be writable");
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: eqdsk_path.clone(),
        });
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(
            loaded_design.source_object_class.as_deref(),
            Some("EQDSKLCFS")
        );
        assert_eq!(loaded_design.coil_count, 0);
        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1);
        assert_eq!(
            designs[0].source_path.as_deref(),
            Some(eqdsk_path.as_path())
        );
        assert_eq!(designs[0].flux_surfaces.len(), 1);

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Info);

        std::fs::remove_file(eqdsk_path).expect("temporary EQDSK fixture should be removable");
        std::fs::remove_file(sidecar_path).expect("temporary EQDSK sidecar should be removable");
    }

    #[test]
    fn dropped_eqdsk_without_sidecar_reports_conversion_required_not_csv() {
        let eqdsk_path = write_temp_eqdsk("SYNTHETIC EQDSK 3 2\n");
        let sidecar_path = viewer_sidecar_path(&eqdsk_path);
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: eqdsk_path.clone(),
        });
        app.update();

        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Error);
        let message = load_status
            .message
            .as_deref()
            .expect("failed EQDSK load should explain the rejection");
        assert!(
            message.contains("EQDSK load rejected"),
            "rejection should name the EQDSK route: {message}"
        );
        assert!(
            message.contains("converted to viewer sidecar"),
            "rejection should give the conversion-required remedy: {message}"
        );
        assert!(
            !message.contains("CSV load rejected"),
            "EQDSK must not fall through to the CSV parser: {message}"
        );
        assert!(app
            .world()
            .resource::<LoadedJsonDesigns>()
            .designs
            .is_empty());
        assert!(!sidecar_path.exists());

        std::fs::remove_file(eqdsk_path).expect("temporary EQDSK fixture should be removable");
    }

    #[test]
    fn dropped_bare_surface_batch_loads_as_one_nested_design() {
        let inner = write_temp_design(&bare_surface_json_text(1.0));
        let outer = write_temp_design(&bare_surface_json_text(1.3));
        let mut app = drop_test_app();
        let window = app.world_mut().spawn_empty().id();

        for path in [&inner, &outer] {
            app.world_mut().write_message(FileDragAndDrop::DroppedFile {
                window,
                path_buf: path.clone(),
            });
        }
        app.update();

        let loaded_design = app.world().resource::<LoadedDesignInfo>();
        assert_eq!(loaded_design.source_kind, "boozer_render_artifact");
        assert_eq!(loaded_design.coil_count, 0);
        assert_eq!(
            loaded_design.conversion_mode.as_deref(),
            Some("flux_surface_only")
        );
        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1);
        assert_eq!(designs[0].source_path.as_deref(), Some(inner.as_path()));
        assert_eq!(designs[0].source_paths, vec![inner.clone(), outer.clone()]);
        assert_eq!(designs[0].flux_surfaces.len(), 2);
        assert_eq!(app.world().resource::<Coils>().0.len(), 0);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            2
        );
        let mut surfaces = app.world_mut().query::<&FluxSurfaceTag>();
        assert_eq!(surfaces.iter(app.world()).count(), 2);
        let load_status = app.world().resource::<DesignLoadStatus>();
        assert_eq!(load_status.severity, DesignLoadSeverity::Warning);
        assert!(load_status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("without complete target labels")));

        std::fs::remove_file(inner).expect("inner temporary fixture should be removable");
        std::fs::remove_file(outer).expect("outer temporary fixture should be removable");
    }

    #[test]
    fn remove_request_drops_one_design_and_its_overlays() {
        let first = write_temp_design(BOOZER_ARTIFACT);
        let second = write_temp_design(BOOZER_ARTIFACT);
        let mut app = drop_test_app();
        app.add_message::<RemoveDesignRequest>()
            .add_systems(Update, apply_remove_requests);
        let window = app.world_mut().spawn_empty().id();
        for path in [&first, &second] {
            app.world_mut().write_message(FileDragAndDrop::DroppedFile {
                window,
                path_buf: path.clone(),
            });
            app.update();
        }
        assert_eq!(app.world().resource::<LoadedJsonDesigns>().designs.len(), 2);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            2
        );

        // Remove the first-loaded design; only the second design (and its overlay)
        // survives, and the surviving design keeps its id.
        let first_id = app.world().resource::<LoadedJsonDesigns>().designs[0].id;
        app.world_mut().write_message(RemoveDesignRequest(first_id));
        app.update();

        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1);
        assert_ne!(designs[0].id, first_id);
        let generated = app.world().resource::<DynamicGeneratedCoils>();
        assert_eq!(generated.entities.len(), 1);
        assert!(generated
            .entities
            .iter()
            .all(|mesh| mesh.design_id != first_id));
        // The coil set was rebuilt from the surviving design alone.
        assert_eq!(app.world().resource::<Coils>().0.len(), 2);

        // Removing the last design returns to the exact bundled boot state: empty list,
        // no overlays, default HUD, and the bundled sample reference coils restored (so
        // "empty list" shows the same scene as a fresh launch, not a blank window).
        let last_id = app.world().resource::<LoadedJsonDesigns>().designs[0].id;
        app.world_mut().write_message(RemoveDesignRequest(last_id));
        app.update();
        assert!(app.world().resource::<LoadedJsonDesigns>().is_empty());
        assert!(app
            .world()
            .resource::<DynamicGeneratedCoils>()
            .entities
            .is_empty());
        assert!(app
            .world()
            .resource::<LoadedDesignInfo>()
            .is_bundled_default());
        let (_, bundled) = crate::state::bundled_dataset();
        assert!(!bundled.is_empty(), "sanity: bundled sample is non-empty");
        assert_eq!(
            app.world().resource::<Coils>().0.len(),
            bundled.len(),
            "remove-all restores the bundled reference coils"
        );

        std::fs::remove_file(first).ok();
        std::fs::remove_file(second).ok();
    }

    #[test]
    fn sync_design_entity_visibility_projects_the_visible_flag_onto_overlays() {
        // The toggle and session-restore only flip a design's `visible` flag; this
        // system is the sole owner that projects it onto the design's overlay entities.
        use crate::state::{LoadedDesignEntityTag, LoadedDesignInfo, LoadedJsonDesigns};

        let mut app = App::new();
        let mut designs = LoadedJsonDesigns::default();
        let id = designs.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::default(),
            None,
        );
        app.insert_resource(designs)
            .add_systems(Update, sync_design_entity_visibility);
        // A freshly spawned overlay starts `Inherited`; the system must hide it while
        // the design is hidden, and reveal it when the flag flips back.
        let overlay = app
            .world_mut()
            .spawn((
                LoadedDesignEntityTag { design_id: id },
                Visibility::Inherited,
            ))
            .id();

        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(id, false);
        app.update();
        assert_eq!(
            *app.world().entity(overlay).get::<Visibility>().unwrap(),
            Visibility::Hidden,
            "a hidden design's overlay must be hidden"
        );

        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(id, true);
        app.update();
        assert_eq!(
            *app.world().entity(overlay).get::<Visibility>().unwrap(),
            Visibility::Inherited,
            "re-showing the design must reveal its overlay"
        );
    }

    #[test]
    fn restore_session_replays_saved_designs_from_manifest() {
        let env_lock = ENV_LOCK.lock().unwrap();
        let artifact = write_temp_design(BOOZER_ARTIFACT);
        let manifest_path = std::env::temp_dir().join(format!(
            "hbt_viewer_session_restore_{}_{}.json",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let saved = crate::state::LoadedJsonDesign {
            id: 0,
            visible: true,
            info: LoadedDesignInfo::none(),
            params: Params::default(),
            coils: CoilSet::default(),
            flux_surfaces: Vec::new(),
            source_path: Some(artifact.clone()),
            source_paths: vec![artifact.clone()],
        };
        assert!(
            crate::session::write_manifest(
                &manifest_path,
                &crate::session::SessionManifest::from_designs(&[saved]),
            ),
            "test fixture manifest must be writable"
        );
        std::env::set_var(crate::session::SESSION_PATH_ENV, &manifest_path);

        let mut app = drop_test_app();
        app.init_resource::<SessionState>()
            .add_systems(Update, restore_session);
        // First frame: restore replays the manifest through the normal ingest path.
        app.update();

        std::env::remove_var(crate::session::SESSION_PATH_ENV);
        drop(env_lock);

        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(designs.len(), 1, "the saved design should be restored");
        assert_eq!(designs[0].source_path.as_deref(), Some(artifact.as_path()));
        assert_eq!(designs[0].info.source_kind, "boozer_render_artifact");
        assert_eq!(app.world().resource::<Coils>().0.len(), 2);
        assert!(app.world().resource::<SessionState>().restored);

        std::fs::remove_file(artifact).ok();
        std::fs::remove_file(manifest_path).ok();
    }

    #[test]
    fn restore_session_replays_nested_surface_entry_as_one_design() {
        let env_lock = ENV_LOCK.lock().unwrap();
        let inner = write_temp_design(&bare_surface_json_text(1.0));
        let outer = write_temp_design(&bare_surface_json_text(1.3));
        let manifest_path = std::env::temp_dir().join(format!(
            "hbt_viewer_session_nested_restore_{}_{}.json",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let saved = crate::state::LoadedJsonDesign {
            id: 0,
            visible: true,
            info: LoadedDesignInfo::none(),
            params: Params::default(),
            coils: CoilSet::default(),
            flux_surfaces: Vec::new(),
            source_path: Some(inner.clone()),
            source_paths: vec![inner.clone(), outer.clone()],
        };
        assert!(
            crate::session::write_manifest(
                &manifest_path,
                &crate::session::SessionManifest::from_designs(&[saved]),
            ),
            "test fixture manifest must be writable"
        );
        std::env::set_var(crate::session::SESSION_PATH_ENV, &manifest_path);

        let mut app = drop_test_app();
        app.init_resource::<SessionState>()
            .add_systems(Update, restore_session);
        app.update();

        std::env::remove_var(crate::session::SESSION_PATH_ENV);
        drop(env_lock);

        let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
        assert_eq!(
            designs.len(),
            1,
            "the nested entry should restore as one design"
        );
        assert_eq!(designs[0].source_path.as_deref(), Some(inner.as_path()));
        assert_eq!(designs[0].source_paths, vec![inner.clone(), outer.clone()]);
        assert_eq!(designs[0].flux_surfaces.len(), 2);
        assert_eq!(
            app.world()
                .resource::<DynamicGeneratedCoils>()
                .entities
                .len(),
            2
        );
        assert!(app.world().resource::<SessionState>().restored);

        std::fs::remove_file(inner).ok();
        std::fs::remove_file(outer).ok();
        std::fs::remove_file(manifest_path).ok();
    }

    /// Counts `CoilsChanged` messages so a test can assert the null-edit guard in
    /// [`apply_visible_dataset`] actually suppresses the write, not merely that some
    /// write happened.
    #[derive(Resource, Default)]
    struct CoilsChangedCount(usize);

    fn count_coils_changed(
        mut reader: MessageReader<CoilsChanged>,
        mut count: ResMut<CoilsChangedCount>,
    ) {
        count.0 += reader.read().count();
    }

    /// System wrapper: `apply_visible_dataset` is a plain function (every lifecycle
    /// caller already holds its own `MessageWriter`), so a test drives it through a
    /// one-line system rather than duplicating its call sites.
    fn apply_visible_dataset_system(
        loaded_jsons: Res<LoadedJsonDesigns>,
        mut app_params: ResMut<AppParams>,
        mut coils: ResMut<Coils>,
        mut coils_changed: MessageWriter<CoilsChanged>,
    ) {
        apply_visible_dataset(
            &loaded_jsons,
            &mut app_params,
            &mut coils,
            &mut coils_changed,
        );
    }

    /// A bare App seeded with `loaded_jsons`, `AppParams`/`Coils` at their defaults
    /// (so the first apply is a genuine change), and a `CoilsChanged` counter fed by
    /// `apply_visible_dataset_system` every frame.
    fn apply_visible_dataset_test_app(loaded_jsons: LoadedJsonDesigns) -> App {
        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<CoilsChangedCount>()
            .insert_resource(loaded_jsons)
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Coils(CoilSet::default()))
            .add_systems(
                Update,
                (apply_visible_dataset_system, count_coils_changed).chain(),
            );
        app
    }

    #[test]
    fn apply_visible_dataset_is_a_noop_when_nothing_observable_changed() {
        // Old behaviour (`app_params.0 = ...; coils.0 = ...; coils_changed.write(...)`
        // unconditionally) fired `CoilsChanged` on every call regardless of whether the
        // recomputed set actually differed, so two calls against the same unchanged
        // visible set would count 2 here. The guard added to `apply_visible_dataset`
        // must stop the count at 1.
        let mut loaded_jsons = LoadedJsonDesigns::default();
        let params = Params {
            bracket_w_mm: 12.5,
            ..Params::default()
        };
        loaded_jsons.add(
            LoadedDesignInfo::none(),
            params,
            CoilSet::from_coils(vec![Coil::new(
                "banana_1".to_string(),
                vec![[1.0, 0.0, 0.0]],
            )]),
            None,
        );
        let mut app = apply_visible_dataset_test_app(loaded_jsons);

        app.update(); // first call: default AppParams/Coils differ from the design -> real change
        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            1,
            "the first apply against a non-default dataset must still fire once"
        );

        app.update(); // second call: identical visible set -> must not fire again
        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            1,
            "re-applying an unchanged visible set must not emit a second CoilsChanged"
        );
    }

    #[test]
    fn toggling_a_design_visibility_emits_coils_changed_exactly_once() {
        // Reproduces the real caller pattern (ui.rs's `Action::ToggleLoadedDesign`):
        // flip one design's `visible` flag, then reapply. Under the old unconditional
        // write this and the follow-up steady-state apply would each count, so the
        // regression this guards against is a toggle silently costing more than one
        // re-mesh + re-audit.
        let mut loaded_jsons = LoadedJsonDesigns::default();
        let hidden_id = loaded_jsons.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::from_coils(vec![Coil::new(
                "banana_a".to_string(),
                vec![[1.0, 0.0, 0.0]],
            )]),
            None,
        );
        loaded_jsons.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::from_coils(vec![Coil::new(
                "banana_b".to_string(),
                vec![[2.0, 0.0, 0.0]],
            )]),
            None,
        );
        let mut app = apply_visible_dataset_test_app(loaded_jsons);

        app.update(); // sync to the two-design baseline: a genuine change
        assert_eq!(app.world().resource::<CoilsChangedCount>().0, 1);
        assert_eq!(app.world().resource::<Coils>().0.len(), 2);

        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(hidden_id, false);
        app.update(); // the toggle: exactly one design leaves the visible set

        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            2,
            "hiding a design changes the visible coil set and must emit exactly once"
        );
        assert_eq!(app.world().resource::<Coils>().0.len(), 1);

        app.update(); // nothing further toggled -> must not double-fire
        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            2,
            "an unchanged visible set after the toggle must not emit again"
        );
    }

    #[test]
    fn persist_session_skips_rewrite_when_the_manifest_is_unchanged() {
        // Old behaviour gated only on `loaded_jsons.is_changed()`, which fires on any
        // `DerefMut` touch -- e.g. the flux-surface opacity slider `DerefMut`s
        // `LoadedJsonDesigns` on every drag frame with no content change -- so the
        // manifest was rewritten to disk every such frame. A no-op rewrite of
        // identical content produces byte-identical output, so a content comparison
        // alone cannot tell a skipped write from a redundant one; the file's mtime
        // (which only advances on an actual `std::fs::write`) can, so this asserts on
        // that instead. A real change (the visibility toggle) must still land.
        let env_lock = ENV_LOCK.lock().unwrap();
        let source = write_temp_design(BOOZER_ARTIFACT);
        let manifest_path = std::env::temp_dir().join(format!(
            "hbt_viewer_session_persist_noop_{}_{}.json",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::env::set_var(crate::session::SESSION_PATH_ENV, &manifest_path);

        let mut loaded_jsons = LoadedJsonDesigns::default();
        let id = loaded_jsons.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::default(),
            Some(source.clone()),
        );

        let mut app = App::new();
        app.insert_resource(SessionState { restored: true })
            .insert_resource(loaded_jsons)
            .add_systems(Update, persist_session);

        app.update(); // first tick with a real, path-carrying design -> creates the file
        let mtime_after_create = manifest_mtime(&manifest_path);

        // A `DerefMut` touch with no actual content change (the slider-drag bug):
        // must not perform another write, so the mtime must not advance. The sleep
        // gives the filesystem clock room to register a write if one wrongly happens.
        std::thread::sleep(std::time::Duration::from_millis(20));
        {
            let mut designs = app.world_mut().resource_mut::<LoadedJsonDesigns>();
            let _ = &mut *designs; // marks is_changed() true without altering content
        }
        app.update();
        assert_eq!(
            manifest_mtime(&manifest_path),
            mtime_after_create,
            "an is_changed() tick with unchanged manifest content must not rewrite the file"
        );

        // A real change (hiding the design) must still be written.
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(id, false);
        app.update();
        assert!(
            manifest_mtime(&manifest_path) > mtime_after_create,
            "a genuine manifest change must still be written to disk"
        );

        std::env::remove_var(crate::session::SESSION_PATH_ENV);
        drop(env_lock);
        std::fs::remove_file(&source).ok();
        std::fs::remove_file(&manifest_path).ok();
    }

    /// The design-lifecycle path wired to the REAL coil display: drop-loading plus
    /// `apply_remove_requests`, plus the whole [`crate::coils::CoilsPlugin`]. The
    /// removal tests assert on the coil entities a user would see, not on the
    /// `CoilsChanged` that is merely supposed to produce them — the bug they guard was
    /// exactly a missing message between the two. The `init_resource` list is what
    /// `CoilsPlugin`'s systems read; the real build gets them from its other plugins.
    fn removal_display_app() -> App {
        crate::coils::init_display_build_pool();
        let mut app = drop_test_app();
        app.add_plugins((
            bevy::asset::AssetPlugin::default(),
            bevy::gizmos::GizmoPlugin,
            crate::coils::CoilsPlugin,
        ))
        .add_message::<RemoveDesignRequest>()
        .init_resource::<crate::scene::CoilAuditCache>()
        .init_resource::<crate::state::ViewMode>()
        .init_resource::<crate::state::ViolationFilter>()
        .init_resource::<crate::state::HardwareContacts>()
        .init_resource::<crate::state::ColorMode>()
        .init_resource::<crate::state::DimNonOverlapping>()
        .init_resource::<crate::state::Clearance>()
        .init_resource::<crate::coil_pairs::CoilPairView>()
        .init_resource::<crate::coil_pairs::FocusedCoilPair>()
        .init_resource::<crate::coil_pairs::HoveredCoilPair>()
        .init_gizmo_group::<crate::orient::AidGizmos>()
        .add_systems(Update, apply_remove_requests);
        app
    }

    /// Load `path` through the drop path and settle: the coil sweeps run off the
    /// schedule, and a spawn only reaches the view pass through a later frame's
    /// `Added<CoilTag>`.
    fn drop_and_settle(app: &mut App, window: Entity, path: &std::path::Path) {
        app.world_mut().write_message(FileDragAndDrop::DroppedFile {
            window,
            path_buf: path.to_path_buf(),
        });
        crate::coils::settle_display_expecting_build(app);
    }

    /// Hide a design exactly the way `ui.rs`'s per-record toggle does: flip the flag,
    /// then reapply the visible dataset.
    fn hide_design_and_settle(app: &mut App, id: LoadedDesignId) {
        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(id, false);
        app.world_mut()
            .run_system_cached(apply_visible_dataset_system)
            .expect("apply_visible_dataset_system runs");
        crate::coils::settle_display(app);
    }

    fn remove_design_and_settle(app: &mut App, id: LoadedDesignId) {
        app.world_mut().write_message(RemoveDesignRequest(id));
        crate::coils::settle_display(app);
    }

    /// Every spawned coil mesh as `(scene coil id, visibility)`, sorted.
    fn coil_mesh_rows(app: &mut App) -> Vec<(String, Visibility)> {
        let mut query = app
            .world_mut()
            .query::<(&crate::state::CoilTag, &Visibility)>();
        let mut rows: Vec<(String, Visibility)> = query
            .iter(app.world())
            .map(|(tag, visibility)| (tag.id.clone(), *visibility))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    #[test]
    fn removing_a_hidden_design_despawns_its_coils() {
        // The leak: `apply_visible_dataset`'s null-edit guard compares the visible
        // params + visible coil set, and removing a HIDDEN design moves neither, so no
        // `CoilsChanged` was written -- and `rebuild_coils`, the only despawner of a
        // coil entity, never ran. The design's coils stayed in the scene, and because
        // `coil_source_shown` answered "shown" for an id whose design is no longer
        // loaded, the very next `apply_view` turned those orphans VISIBLE, with no list
        // row left anywhere to hide or remove them.
        let first = write_temp_design(BOOZER_ARTIFACT);
        let second = write_temp_design(BOOZER_ARTIFACT);
        let mut app = removal_display_app();
        let window = app.world_mut().spawn_empty().id();
        drop_and_settle(&mut app, window, &first);
        drop_and_settle(&mut app, window, &second);

        let doomed_id = app.world().resource::<LoadedJsonDesigns>().designs[1].id;
        let doomed_prefix = format!("{}:", crate::state::scene_design_prefix(doomed_id));
        hide_design_and_settle(&mut app, doomed_id);
        assert!(
            coil_mesh_rows(&mut app)
                .iter()
                .any(|(id, _)| id.starts_with(&doomed_prefix)),
            "a hidden design keeps its meshes (that is what makes re-showing it cheap), \
             so the removal below has something to despawn"
        );

        remove_design_and_settle(&mut app, doomed_id);

        let leaked: Vec<(String, Visibility)> = coil_mesh_rows(&mut app)
            .into_iter()
            .filter(|(id, _)| id.starts_with(&doomed_prefix))
            .collect();
        assert!(
            leaked.is_empty(),
            "removing a hidden design must despawn its coil meshes; these survived: {leaked:?}"
        );
        assert!(
            !coil_mesh_rows(&mut app).is_empty(),
            "sanity: the surviving design's coils are still drawn"
        );

        std::fs::remove_file(first).ok();
        std::fs::remove_file(second).ok();
    }

    /// Regression guard on the case that already worked: when the removed design was
    /// the visible one, the visible coil set really does change, so the null-edit guard
    /// lets the refresh through. The always-signal removal path must not regress it.
    #[test]
    fn removing_the_last_visible_design_despawns_its_coils_and_keeps_the_hidden_one() {
        let first = write_temp_design(BOOZER_ARTIFACT);
        let second = write_temp_design(BOOZER_ARTIFACT);
        let mut app = removal_display_app();
        let window = app.world_mut().spawn_empty().id();
        drop_and_settle(&mut app, window, &first);
        drop_and_settle(&mut app, window, &second);

        let visible_id = app.world().resource::<LoadedJsonDesigns>().designs[0].id;
        let hidden_id = app.world().resource::<LoadedJsonDesigns>().designs[1].id;
        let visible_prefix = format!("{}:", crate::state::scene_design_prefix(visible_id));
        let hidden_prefix = format!("{}:", crate::state::scene_design_prefix(hidden_id));
        hide_design_and_settle(&mut app, hidden_id);

        remove_design_and_settle(&mut app, visible_id);

        let rows = coil_mesh_rows(&mut app);
        assert!(
            !rows.iter().any(|(id, _)| id.starts_with(&visible_prefix)),
            "the removed design's coil meshes must be gone: {rows:?}"
        );
        let survivors: Vec<&(String, Visibility)> = rows
            .iter()
            .filter(|(id, _)| id.starts_with(&hidden_prefix))
            .collect();
        assert!(
            !survivors.is_empty(),
            "the design that merely stayed hidden keeps its meshes: {rows:?}"
        );
        assert!(
            survivors
                .iter()
                .all(|(_, visibility)| *visibility == Visibility::Hidden),
            "and stays hidden: {survivors:?}"
        );

        std::fs::remove_file(first).ok();
        std::fs::remove_file(second).ok();
    }

    #[test]
    fn persist_session_retries_after_a_failed_write() {
        // `write_manifest` used to return `()`, swallowing create_dir/serialize/write
        // failures behind a warn!, so `persist_session` latched its "last written"
        // baseline to content that never reached the disk. One ENOSPC (or an unwritable
        // state directory) and the session stopped being saved until the manifest
        // content changed again -- i.e. silently, for the rest of the run.
        let env_lock = ENV_LOCK.lock().unwrap();
        let source = write_temp_design(BOOZER_ARTIFACT);
        // A regular file standing where the manifest's parent directory must be, so the
        // first write cannot even create its directory. Deleting it later clears the
        // obstruction without changing the manifest's content by one byte.
        let blocker = std::env::temp_dir().join(format!(
            "hbt_viewer_session_retry_{}_{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&blocker, "not a directory").expect("blocker file writable");
        let manifest_path = blocker.join("session.json");
        std::env::set_var(crate::session::SESSION_PATH_ENV, &manifest_path);

        let mut loaded_jsons = LoadedJsonDesigns::default();
        loaded_jsons.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::default(),
            Some(source.clone()),
        );
        let mut app = App::new();
        app.insert_resource(SessionState { restored: true })
            .insert_resource(loaded_jsons)
            .add_systems(Update, persist_session);

        app.update(); // the write fails: nothing on disk, nothing to latch
        assert!(
            !manifest_path.exists(),
            "sanity: the blocked write really did not produce a manifest"
        );

        std::fs::remove_file(&blocker).expect("blocker file removable");
        // The same content again, on the next `is_changed()` tick -- a bare `DerefMut`
        // touch, exactly what a parked slider drag produces. A latched baseline would
        // compare equal here and skip the write forever.
        {
            let mut designs = app.world_mut().resource_mut::<LoadedJsonDesigns>();
            let _ = &mut *designs;
        }
        app.update();
        assert!(
            manifest_path.exists(),
            "a write that failed must not be remembered as done: the next tick must retry"
        );
        assert_eq!(
            crate::session::read_manifest(&manifest_path).designs.len(),
            1,
            "and the retry must write the real manifest"
        );

        std::env::remove_var(crate::session::SESSION_PATH_ENV);
        drop(env_lock);
        std::fs::remove_file(&source).ok();
        std::fs::remove_file(&manifest_path).ok();
        std::fs::remove_dir(&blocker).ok();
    }

    fn manifest_mtime(path: &std::path::Path) -> std::time::SystemTime {
        std::fs::metadata(path)
            .expect("manifest file should exist")
            .modified()
            .expect("mtime should be available on this platform")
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

    #[test]
    fn eqdsk_flux_surface_material_is_visually_distinct_from_simsopt_surfaces() {
        let eqdsk = flux_surface_material(0.34, "hbt_ep_eqdsk_equilibrium");
        let simsopt = flux_surface_material(0.34, "simsopt_surrogate_vacuum");

        assert_ne!(eqdsk.base.base_color, simsopt.base.base_color);
        assert!((eqdsk.base.base_color.alpha() - 0.34).abs() < 1e-6);
        assert_eq!(eqdsk.base.alpha_mode, AlphaMode::Blend);
        assert!(eqdsk.base.double_sided);
        assert_eq!(eqdsk.base.cull_mode, None);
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

    fn write_temp_csv(text: &str) -> PathBuf {
        let unique_id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hbt_viewer_drop_fixture_{}_{}.csv",
            std::process::id(),
            unique_id
        ));
        std::fs::write(&path, text).expect("temporary CSV fixture should be writable");
        path
    }

    fn mounting_csv(include_capability: bool) -> String {
        let mut text = String::new();
        if include_capability {
            text.push_str("# mounting_layout: hbt_ep_banana_tip_v1\n");
        }
        text.push_str("coil_id,point_index,x_m,y_m,z_m,current_kA\n");
        for n in 1..=10 {
            text.push_str(&format!("{n},0,{n},0,1,1\n{n},1,{n},0,-1,1\n"));
        }
        text
    }

    fn write_temp_umbilic_txt(text: &str) -> PathBuf {
        let unique_id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coil1-data-fixture_{}_{}.txt",
            std::process::id(),
            unique_id
        ));
        std::fs::write(&path, text).expect("temporary umbilic fixture should be writable");
        path
    }

    fn write_temp_eqdsk(text: &str) -> PathBuf {
        let unique_id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hbt_viewer_eqdsk_fixture_{}_{}.eqdsk",
            std::process::id(),
            unique_id
        ));
        std::fs::write(&path, text).expect("temporary EQDSK fixture should be writable");
        path
    }

    fn bare_surface_json_text(major_radius: f64) -> String {
        serde_json::json!({
            "simsopt_objs": {
                "SurfaceXYZTensorFourier1": {
                    "@class": "SurfaceXYZTensorFourier",
                    "nfp": 1,
                    "stellsym": true,
                    "mpol": 1,
                    "ntor": 1,
                    "clamped_dims": [false, false, false],
                    "dofs": {
                        "@class": "DOFs",
                        "names": ["x(0,0)", "x(1,0)", "z(2,0)"],
                        "x": {
                            "@class": "array",
                            "data": [major_radius, 0.2, 0.2]
                        }
                    }
                }
            }
        })
        .to_string()
    }

    fn eqdsk_lcfs_artifact_text() -> String {
        serde_json::json!({
            "artifact_type": "hbt_clearance_boozer_render_artifact",
            "schema_version": 1,
            "source": {
                "display_name": "HBT_105995_06.eqdsk",
                "source_sha256": "abc123",
                "contract_family": "hbt_ep_eqdsk_equilibrium",
                "source_object_class": "EQDSKLCFS",
                "conversion_mode": "flux_surface_only",
                "vacuum_lineage_ok": false,
                "finite_current_lineage_ok": false,
                "promotion_eligible": false
            },
            "units": "m",
            "coordinate_frame": "simsopt_xyz_m",
            "coils": [],
            "flux_surfaces": [{
                "id": "eqdsk_lcfs",
                "volume_label": 0.425,
                "positions": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                "indices": [0, 1, 2]
            }],
            "validation": {
                "lcfs_boundary_points": 3,
                "toroidal_segments": 1,
                "pappus_volume_m3": 0.425
            }
        })
        .to_string()
    }
}
