//! CSV drag-drop / file-dialog load + recompute.
//!
//! Ports the HTML viewer's two CSV ingest paths onto the Bevy spine:
//!
//! 1. **Drag-drop** a `.csv` onto the window (`FileDragAndDrop::DroppedFile`).
//! 2. The UI's **"Load CSV" button** (or the `L` shortcut) opens a native file
//!    dialog ([`rfd::FileDialog`]).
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
//! File reading is **native** (`std::fs::read_to_string`). The web build needs
//! `web-sys` drag-drop glue and the async `rfd` dialog, which is a later wave;
//! this module is native-only for now (the whole app is desktop-first today).
//!
//! CSV text and the on-disk file are external input, so every failure on that
//! boundary is surfaced loudly (`warn!`/`error!`) rather than swallowed: a bad
//! drop or an unreadable file leaves the current dataset untouched and logs why.

use std::path::Path;

use bevy::prelude::*;
use hbt_clearance_core::{parse_coil_csv, CsvParseError};

use crate::state::{AppParams, Coils, CoilsChanged};

/// Installs the CSV ingest: registers the [`OpenCsvDialogRequest`] message,
/// wires the drag-drop and dialog systems, and the `L` keyboard shortcut.
pub struct CsvPlugin;

impl Plugin for CsvPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<OpenCsvDialogRequest>().add_systems(
            Update,
            (
                request_dialog_on_shortcut,
                open_dialog,
                accept_dropped_files,
            ),
        );
    }
}

/// Buffered request to open the "Load CSV" file dialog.
///
/// The UI plugin's "Load CSV" button writes this (and the `L` shortcut here
/// does too); [`open_dialog`] consumes it and opens the native picker. Kept as
/// a message — rather than calling the dialog directly from the button — so the
/// blocking picker lives in exactly one system and the UI stays decoupled from
/// the file-IO layer (SSOT for the load action).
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

/// On an [`OpenCsvDialogRequest`], open the native CSV file picker and load the
/// chosen file. The picker is synchronous, which is acceptable for this manual,
/// user-initiated action on native (the user is deliberately pausing to pick a
/// file). Coalesces multiple requests in one frame into a single dialog — a
/// burst of `L` presses or button clicks should not stack pickers.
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

    load_path(&path, &mut app_params, &mut coils, &mut coils_changed);
}

/// Handle files dropped onto the window. Native `FileDragAndDrop` carries the
/// on-disk `path_buf`, so we read it directly. Hover/cancel variants are
/// ignored (no payload to load).
fn accept_dropped_files(
    mut drops: MessageReader<FileDragAndDrop>,
    mut app_params: ResMut<AppParams>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            load_path(path_buf, &mut app_params, &mut coils, &mut coils_changed);
        }
    }
}

/// Read a CSV file from disk and feed it through [`load_coils`]. A read failure
/// (missing file, permissions, non-UTF-8) is the IO boundary — reported with
/// `error!` and the current dataset is left untouched.
fn load_path(
    path: &Path,
    app_params: &mut AppParams,
    coils: &mut Coils,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    match std::fs::read_to_string(path) {
        Ok(text) => load_coils(&text, app_params, coils, coils_changed),
        Err(err) => error!("could not read CSV '{}': {err}", path.display()),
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
