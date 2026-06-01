//! CSV drag-drop / file-dialog load + recompute.
//!
//! Ports the HTML viewer's two CSV ingest paths onto the Bevy spine:
//!
//! 1. **Drag-drop** a `.csv` onto the window (`FileDragAndDrop::DroppedFile`).
//!    Native only — on web Bevy's drag-drop event carries no file bytes, so the
//!    canvas drop path is deferred (see the web-acquisition note below); the rfd
//!    button is the web load path.
//! 2. The UI's **"Load CSV" button** (or the `L` shortcut) opens a file dialog.
//!    Native uses the synchronous [`rfd::FileDialog`]; web uses the asynchronous
//!    [`rfd::AsyncFileDialog`], which returns the picked file's *bytes* (the wasm
//!    sandbox cannot read arbitrary filesystem paths).
//!
//! Both feed the shared [`load_coils`] pipeline:
//! [`parse_coil_csv`] → [`Params::apply_meta`] → swap the `AppParams` + `Coils`
//! resources → fire [`CoilsChanged`]. The spine's `recompute_reports`
//! (`PreUpdate`, in [`crate::scene`]) and the coils plugin both react to
//! `CoilsChanged`, so this module deliberately does NOT recompute `Clearance`,
//! `Interference`, or rebuild meshes — that would duplicate (and race) their
//! work. Resource ownership stays single-source: this module owns the swap of
//! `AppParams`/`Coils`, the scene plugin owns the reports.
//!
//! **Cross-platform file acquisition** is the only thing that differs between
//! native and web, and it is the only target-cfg in the crate:
//! - Native (`#[cfg(not(target_arch = "wasm32"))]`): drag-drop reads the dropped
//!   `path_buf` and the button opens the blocking [`rfd::FileDialog`]; both read
//!   the file with [`std::fs::read_to_string`] and call [`load_coils`] inline.
//! - Web (`#[cfg(target_arch = "wasm32")]`): the button spawns an async task
//!   (`wasm_bindgen_futures::spawn_local`) that drives [`rfd::AsyncFileDialog`],
//!   reads the [`rfd::FileHandle`] bytes, and sends the decoded `String` back into
//!   the Bevy world over an `mpsc` channel; a polling system drains it and calls
//!   the *same* [`load_coils`]. Acquisition diverges; the load pipeline does not.
//!
//! CSV text and the on-disk file are external input, so every failure on that
//! boundary is surfaced loudly (`warn!`/`error!`) rather than swallowed: a bad
//! drop or an unreadable file leaves the current dataset untouched and logs why.

use bevy::prelude::*;
use hbt_clearance_core::{parse_coil_csv, CsvParseError};

use crate::state::{AppParams, Coils, CoilsChanged};

/// Installs the CSV ingest: registers the [`OpenCsvDialogRequest`] message,
/// wires the file-dialog and (native) drag-drop systems, and the `L` shortcut.
///
/// File *acquisition* is the only target-divergent part: native registers the
/// synchronous picker plus drag-drop; web registers the async picker driver plus
/// the channel-draining system (and the `LoadedCsvChannel` resource). The shared
/// [`load_coils`] sink is registered the same on both.
pub struct CsvPlugin;

impl Plugin for CsvPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<OpenCsvDialogRequest>()
            .add_systems(Update, request_dialog_on_shortcut);

        #[cfg(not(target_arch = "wasm32"))]
        app.add_systems(Update, (open_dialog, accept_dropped_files));

        #[cfg(target_arch = "wasm32")]
        {
            app.insert_non_send_resource(LoadedCsvChannel::new())
                .add_systems(Update, (open_dialog, drain_loaded_csv));
        }
    }
}

/// Buffered request to open the "Load CSV" file dialog.
///
/// The UI plugin's "Load CSV" button writes this (and the `L` shortcut here
/// does too); [`open_dialog`] consumes it and opens the picker. Kept as a message
/// — rather than calling the dialog directly from the button — so the picker
/// lives in exactly one system and the UI stays decoupled from the file-IO layer
/// (SSOT for the load action).
#[derive(Message, Debug, Clone, Copy)]
pub struct OpenCsvDialogRequest;

/// `L` opens the load dialog, mirroring the HTML viewer's keyboard shortcut.
/// `just_pressed` so the dialog opens once per key press, not every frame the
/// key is held.
fn request_dialog_on_shortcut(
    keys: Res<ButtonInput<KeyCode>>,
    mut requests: MessageWriter<OpenCsvDialogRequest>,
) {
    if keys.just_pressed(KeyCode::KeyL) {
        requests.write(OpenCsvDialogRequest);
    }
}

/// On an [`OpenCsvDialogRequest`] (native), open the synchronous CSV file picker
/// and load the chosen file. The picker is synchronous, which is acceptable for
/// this manual, user-initiated action on native (the user is deliberately pausing
/// to pick a file). Coalesces multiple requests in one frame into a single dialog
/// — a burst of `L` presses or button clicks should not stack pickers.
#[cfg(not(target_arch = "wasm32"))]
fn open_dialog(
    mut requests: MessageReader<OpenCsvDialogRequest>,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    if requests.read().count() == 0 {
        return;
    }

    let Some(path) = rfd::FileDialog::new()
        .add_filter("CSV", &["csv"])
        .pick_file()
    else {
        // User dismissed the dialog — not an error, nothing to load.
        return;
    };

    match std::fs::read_to_string(&path) {
        Ok(text) => load_coils(&text, &mut app_params, &mut coils, &mut coils_changed),
        Err(err) => error!("could not read CSV '{}': {err}", path.display()),
    }
}

/// Handle files dropped onto the window (native). Native `FileDragAndDrop`
/// carries the on-disk `path_buf`, so we read it directly. Hover/cancel variants
/// are ignored (no payload to load).
///
/// Web canvas drag-drop is deferred: Bevy's `FileDragAndDrop` event carries no
/// bytes on web, so a faithful web drop needs a `web-sys` `drop` listener that
/// reads the dropped `File` → `ArrayBuffer` and feeds bytes through the same
/// `LoadedCsvChannel`. Until then the rfd "Load CSV" button is the web load path.
// web drag-drop: future — needs a web-sys `drop` listener feeding `LoadedCsvChannel`.
#[cfg(not(target_arch = "wasm32"))]
fn accept_dropped_files(
    mut drops: MessageReader<FileDragAndDrop>,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            match std::fs::read_to_string(path_buf) {
                Ok(text) => load_coils(&text, &mut app_params, &mut coils, &mut coils_changed),
                Err(err) => error!("could not read CSV '{}': {err}", path_buf.display()),
            }
        }
    }
}

/// Web-only bridge from the async file picker back into the Bevy world.
///
/// The async task (spawned by [`open_dialog`]) runs off the ECS schedule, so it
/// cannot touch resources directly; it sends the decoded CSV `String` over this
/// `mpsc` channel and [`drain_loaded_csv`] applies it on the main schedule. Held
/// as a `NonSend` resource because `mpsc::Receiver` is `Send` but not `Sync`
/// (wasm is single-threaded, so `NonSend` is the right, dependency-free fit — no
/// extra `Sync` channel crate needed).
#[cfg(target_arch = "wasm32")]
struct LoadedCsvChannel {
    sender: std::sync::mpsc::Sender<String>,
    receiver: std::sync::mpsc::Receiver<String>,
}

#[cfg(target_arch = "wasm32")]
impl LoadedCsvChannel {
    fn new() -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        Self { sender, receiver }
    }
}

/// On an [`OpenCsvDialogRequest`] (web), drive the asynchronous [`rfd`] picker.
///
/// The picker must be async on wasm (the browser file dialog resolves a JS
/// `Promise`); [`wasm_bindgen_futures::spawn_local`] runs that future to
/// completion on the browser's microtask queue. The future reads the picked
/// file's bytes ([`rfd::FileHandle::read`] → `Vec<u8>`), decodes UTF-8, and sends
/// the `String` over the channel. [`drain_loaded_csv`] picks it up next frame and
/// calls the shared [`load_coils`]. Coalesces a burst of requests into one
/// dialog, matching the native path.
#[cfg(target_arch = "wasm32")]
fn open_dialog(
    mut requests: MessageReader<OpenCsvDialogRequest>,
    channel: bevy::ecs::system::NonSend<LoadedCsvChannel>,
) {
    if requests.read().count() == 0 {
        return;
    }

    let sender = channel.sender.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let Some(handle) = rfd::AsyncFileDialog::new()
            .add_filter("CSV", &["csv"])
            .pick_file()
            .await
        else {
            // User dismissed the dialog — not an error, nothing to load.
            return;
        };

        let bytes = handle.read().await;
        match String::from_utf8(bytes) {
            Ok(text) => {
                // The receiver lives as long as the app, so a send error only
                // happens if the world is being torn down; nothing to load then.
                if sender.send(text).is_err() {
                    warn!("CSV load dropped: receiver gone (app shutting down?)");
                }
            }
            Err(err) => error!("picked CSV is not valid UTF-8: {err}"),
        }
    });
}

/// Web-only: drain any CSV text delivered by the async picker and feed it through
/// the shared [`load_coils`]. Runs every frame; a frame with no delivered file is
/// a cheap empty drain.
#[cfg(target_arch = "wasm32")]
fn drain_loaded_csv(
    channel: bevy::ecs::system::NonSend<LoadedCsvChannel>,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    while let Ok(text) = channel.receiver.try_recv() {
        load_coils(&text, &mut app_params, &mut coils, &mut coils_changed);
    }
}

/// The shared load pipeline: parse the CSV text, overlay its metadata onto the
/// params, swap in the new coils, and fire [`CoilsChanged`] so the spine
/// recomputes the reports and the coils plugin rebuilds its meshes.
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
fn load_coils(
    text: &str,
    app_params: &mut AppParams,
    coils: &mut Coils,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    match parse_coil_csv(text) {
        Ok(parsed) => {
            app_params
                .0
                .apply_meta(parsed.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            coils.0 = parsed.coils;
            coils_changed.write(CoilsChanged);
            info!("loaded {} coils from CSV", coils.0.len());
        }
        Err(err @ CsvParseError::NoCoils) => {
            warn!("CSV load rejected: {err}; keeping current coils");
        }
    }
}
