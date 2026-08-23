//! Persistent session manifest: which design files were loaded, so the viewer
//! restores them on the next launch.
//!
//! The manifest stores **pointers to the source files** (absolute path(s) +
//! per-design visibility), never a geometry snapshot. The design files on disk stay
//! the single source of truth: on launch the viewer replays each load through the
//! normal ingest pipeline ([`crate::csv_load`]), so a restored design is
//! byte-identical to one the user just dropped — including raw-Simsopt decode,
//! multi-file nested flux-surface sets, and the sidecar self-heal. A source file
//! that has moved or been deleted is simply skipped (and pruned from the manifest),
//! never a hard failure.
//!
//! This is a per-user *cache*, not integrity data, so a missing or corrupt manifest
//! degrades to "nothing to restore" rather than an error — the viewer still boots to
//! its bundled default scene.
//!
//! Native-only. The web build has no filesystem path for a dropped file (the browser
//! sandbox hands back bytes, not a path), so there is nothing stable to persist;
//! `csv_load` registers the restore/persist systems on native only, mirroring how
//! drag-drop and the converter self-heal are already native-only.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::LoadedJsonDesign;

/// Env var pointing at an explicit manifest file, overriding [`default_session_path`].
/// Set it to the empty string to disable persistence entirely (used by tests and CI
/// so a run never reads or writes the real user manifest).
pub const SESSION_PATH_ENV: &str = "HBT_VIEWER_SESSION_PATH";

/// Per-user directory holding the viewer's state, under the resolved state/home base.
const APP_DIR: &str = "hbt-clearance-viewer";
/// Manifest file name within [`APP_DIR`].
const SESSION_FILE: &str = "session.json";

/// On-disk schema version. Bumped only if the entry shape changes incompatibly; a
/// manifest with an unrecognised version is treated as empty (forward-safe cache).
const MANIFEST_VERSION: u32 = 1;

/// One remembered design: the source file to re-load and whether it was visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDesignEntry {
    /// Primary absolute path the user loaded. This is the only path for ordinary
    /// loads and the first path for a multi-file nested flux-surface design.
    pub path: PathBuf,
    /// Remaining source paths for a multi-file design, in load order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_paths: Vec<PathBuf>,
    /// Whether the design's geometry was shown when the session was saved.
    pub visible: bool,
}

impl SessionDesignEntry {
    pub fn source_paths(&self) -> Vec<PathBuf> {
        std::iter::once(self.path.clone())
            .chain(self.additional_paths.iter().cloned())
            .collect()
    }
}

/// The remembered set of loaded designs, in load order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionManifest {
    /// Schema version; see [`MANIFEST_VERSION`].
    #[serde(default)]
    pub version: u32,
    /// Loaded designs to restore, oldest-loaded first.
    #[serde(default)]
    pub designs: Vec<SessionDesignEntry>,
}

impl SessionManifest {
    /// Build a manifest from the live design list, keeping only designs that carry
    /// source path(s). A path-less design (web-loaded bytes, or any future in-memory
    /// design) cannot be re-loaded from disk, so it is omitted rather than written as
    /// an un-restorable entry.
    pub fn from_designs(designs: &[LoadedJsonDesign]) -> Self {
        Self {
            version: MANIFEST_VERSION,
            designs: designs
                .iter()
                .filter_map(manifest_entry_for_design)
                .collect(),
        }
    }
}

fn manifest_entry_for_design(design: &LoadedJsonDesign) -> Option<SessionDesignEntry> {
    let source_paths = if design.source_paths.is_empty() {
        design.source_path.iter().cloned().collect()
    } else {
        design.source_paths.clone()
    };
    let mut source_paths = source_paths.into_iter();
    let path = source_paths.next()?;
    Some(SessionDesignEntry {
        path,
        additional_paths: source_paths.collect(),
        visible: design.visible,
    })
}

/// The manifest file path, or `None` when persistence is disabled.
///
/// Resolution order:
/// 1. [`SESSION_PATH_ENV`] set and non-empty → that exact file.
/// 2. [`SESSION_PATH_ENV`] set to empty → `None` (explicit opt-out).
/// 3. Unset → [`default_session_path`] under the per-user state directory.
pub fn session_file_path() -> Option<PathBuf> {
    match std::env::var_os(SESSION_PATH_ENV) {
        Some(value) if value.is_empty() => None,
        Some(value) => Some(PathBuf::from(value)),
        None => default_session_path(),
    }
}

/// `$XDG_STATE_HOME/hbt-clearance-viewer/session.json`, falling back to
/// `$HOME/.local/state/...`. `None` only if neither base var is set (no writable
/// home), which disables persistence rather than guessing a path.
fn default_session_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(base.join(APP_DIR).join(SESSION_FILE))
}

/// Read the manifest at `path`. A missing file is the normal first-run state (empty
/// manifest); an unreadable or malformed file degrades to empty as well — a corrupt
/// session cache must never block the viewer from booting — with the reason logged.
pub fn read_manifest(path: &Path) -> SessionManifest {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return SessionManifest::default()
        }
        Err(err) => {
            bevy::log::warn!(
                "could not read session manifest '{}': {err}; starting with no restored designs",
                path.display()
            );
            return SessionManifest::default();
        }
    };
    match serde_json::from_str::<SessionManifest>(&text) {
        Ok(manifest) if manifest.version == MANIFEST_VERSION => manifest,
        Ok(manifest) => {
            bevy::log::warn!(
                "session manifest '{}' has version {} (expected {MANIFEST_VERSION}); ignoring it",
                path.display(),
                manifest.version
            );
            SessionManifest::default()
        }
        Err(err) => {
            bevy::log::warn!(
                "session manifest '{}' is malformed: {err}; starting with no restored designs",
                path.display()
            );
            SessionManifest::default()
        }
    }
}

/// Write `manifest` to `path`, creating the parent directory if needed; returns
/// whether the file on disk now holds `manifest`. A failure is logged and never
/// propagated — failing to persist a session is a degraded experience, not a
/// correctness fault — but it IS reported, because a caller that remembers what it
/// last wrote would otherwise record a failed write (a full disk, a read-only
/// directory) as done and stop retrying until the content changes again.
#[must_use = "a caller that caches what it last wrote must not latch a failed write"]
pub fn write_manifest(path: &Path, manifest: &SessionManifest) -> bool {
    if let Some(parent) = path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            bevy::log::warn!(
                "could not create session directory '{}': {err}; session not saved",
                parent.display()
            );
            return false;
        }
    }
    let text = match serde_json::to_string_pretty(manifest) {
        Ok(text) => text,
        Err(err) => {
            bevy::log::warn!("could not serialize session manifest: {err}; session not saved");
            return false;
        }
    };
    if let Err(err) = std::fs::write(path, text) {
        bevy::log::warn!(
            "could not write session manifest '{}': {err}; session not saved",
            path.display()
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::{CoilSet, Params};

    use crate::state::LoadedDesignInfo;

    fn design(path: Option<&str>, visible: bool) -> LoadedJsonDesign {
        LoadedJsonDesign {
            id: 0,
            visible,
            info: LoadedDesignInfo::csv("d", 0),
            params: Params::default(),
            coils: CoilSet::default(),
            flux_surfaces: Vec::new(),
            source_path: path.map(PathBuf::from),
            source_paths: path.map(PathBuf::from).into_iter().collect(),
        }
    }

    #[test]
    fn manifest_round_trips_through_json() {
        let manifest = SessionManifest {
            version: MANIFEST_VERSION,
            designs: vec![
                SessionDesignEntry {
                    path: PathBuf::from("/runs/a.json"),
                    additional_paths: Vec::new(),
                    visible: true,
                },
                SessionDesignEntry {
                    path: PathBuf::from("/runs/b.json"),
                    additional_paths: Vec::new(),
                    visible: false,
                },
            ],
        };
        let text = serde_json::to_string_pretty(&manifest).expect("serialize");
        let parsed: SessionManifest = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn from_designs_keeps_only_designs_with_a_source_path() {
        // A path-less design (e.g. a web-loaded one) cannot be restored from disk, so
        // it is dropped; visibility is carried through for the rest.
        let designs = vec![
            design(Some("/runs/a.json"), true),
            design(None, true),
            design(Some("/runs/c.json"), false),
        ];
        let manifest = SessionManifest::from_designs(&designs);
        assert_eq!(manifest.version, MANIFEST_VERSION);
        assert_eq!(
            manifest.designs,
            vec![
                SessionDesignEntry {
                    path: PathBuf::from("/runs/a.json"),
                    additional_paths: Vec::new(),
                    visible: true,
                },
                SessionDesignEntry {
                    path: PathBuf::from("/runs/c.json"),
                    additional_paths: Vec::new(),
                    visible: false,
                },
            ]
        );
    }

    #[test]
    fn from_designs_preserves_multi_source_design_as_one_entry() {
        let mut design = design(Some("/runs/inner.json"), true);
        design.source_paths = vec![
            PathBuf::from("/runs/inner.json"),
            PathBuf::from("/runs/outer.json"),
        ];

        let manifest = SessionManifest::from_designs(&[design]);
        assert_eq!(
            manifest.designs,
            vec![SessionDesignEntry {
                path: PathBuf::from("/runs/inner.json"),
                additional_paths: vec![PathBuf::from("/runs/outer.json")],
                visible: true,
            }]
        );
        assert_eq!(
            manifest.designs[0].source_paths(),
            vec![
                PathBuf::from("/runs/inner.json"),
                PathBuf::from("/runs/outer.json"),
            ]
        );
    }

    #[test]
    fn read_manifest_treats_missing_file_as_empty() {
        let path = std::env::temp_dir().join("hbt_viewer_session_definitely_absent_42.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_manifest(&path), SessionManifest::default());
    }

    #[test]
    fn write_then_read_round_trips_on_disk() {
        let path = std::env::temp_dir().join(format!(
            "hbt_viewer_session_rw_{}_{}.json",
            std::process::id(),
            // A fixed suffix is fine: each test process owns its temp dir slot and the
            // file is removed at the end.
            "rw"
        ));
        let manifest = SessionManifest::from_designs(&[design(Some("/runs/a.json"), false)]);
        assert!(
            write_manifest(&path, &manifest),
            "a write to a writable temp path must report success"
        );
        assert_eq!(read_manifest(&path), manifest);
        std::fs::remove_file(&path).expect("temp session file removable");
    }

    /// `write_manifest` used to return `()`, so `persist_session` could not tell a
    /// completed write from a logged-and-swallowed failure and latched its
    /// "last written" baseline either way — a full disk or an unwritable state
    /// directory silently stopped the session from ever being saved again.
    #[test]
    fn write_manifest_reports_failure_when_the_path_is_unwritable() {
        // A regular file standing where the parent directory must be: `create_dir_all`
        // cannot create it, so the write cannot even be attempted.
        let blocker = std::env::temp_dir().join(format!(
            "hbt_viewer_session_blocker_{}.json",
            std::process::id()
        ));
        std::fs::write(&blocker, "not a directory").expect("temp blocker file writable");
        let path = blocker.join("session.json");

        assert!(
            !write_manifest(&path, &SessionManifest::default()),
            "a write under a non-directory parent must report failure, not success"
        );

        std::fs::remove_file(&blocker).expect("temp blocker file removable");
    }
}
