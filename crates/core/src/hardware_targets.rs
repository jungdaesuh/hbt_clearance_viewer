//! Shared HBT-EP hardware target inventory.
//!
//! The viewer, raw contact reporter, and toroidal phase scan must harvest the
//! same GLB nodes for coil↔hardware checks. This module owns that inventory so a
//! target-set change has one source of truth.

/// One named GLB group used by the clearance viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardwareGroup {
    Vessel,
    Shells,
    Sensors,
    Solenoid,
    Remc,
    FramePieces,
    Sample,
    Banana,
    LimiterSections,
    QuartzSpoolsGeneric,
    QuartzSpoolsThick,
    Umbilic,
    CadCoil,
    GeneratedCoil,
}

impl HardwareGroup {
    /// All viewer groups in the UI / harvest order.
    pub const ALL: [HardwareGroup; 14] = [
        HardwareGroup::Vessel,
        HardwareGroup::Shells,
        HardwareGroup::Sensors,
        HardwareGroup::Solenoid,
        HardwareGroup::Remc,
        HardwareGroup::FramePieces,
        HardwareGroup::Sample,
        HardwareGroup::Banana,
        HardwareGroup::LimiterSections,
        HardwareGroup::QuartzSpoolsGeneric,
        HardwareGroup::QuartzSpoolsThick,
        HardwareGroup::Umbilic,
        HardwareGroup::CadCoil,
        HardwareGroup::GeneratedCoil,
    ];

    /// Hardware targets loaded coils must not collide with. Legacy banana
    /// frame/collar nodes, CAD/generated coil overlays, and the `Umbilic` part are
    /// rendered for context only and are intentionally excluded from this contact
    /// set. The limiter sections and the two quartz-spool rings are Vectorworks
    /// STEP parts tessellated directly by `tools/build_hbt_assembly.py`.
    pub const STATIC_HARDWARE: [HardwareGroup; 10] = [
        HardwareGroup::Vessel,
        HardwareGroup::Shells,
        HardwareGroup::Sensors,
        HardwareGroup::Solenoid,
        HardwareGroup::Remc,
        HardwareGroup::FramePieces,
        HardwareGroup::Sample,
        HardwareGroup::LimiterSections,
        HardwareGroup::QuartzSpoolsGeneric,
        HardwareGroup::QuartzSpoolsThick,
    ];

    /// Stable machine-readable target key used by JSON reporters.
    pub fn key(&self) -> &'static str {
        match self {
            HardwareGroup::Vessel => "vessel",
            HardwareGroup::Shells => "shells",
            HardwareGroup::Sensors => "sensors",
            HardwareGroup::Solenoid => "solenoid",
            HardwareGroup::Remc => "remc",
            HardwareGroup::FramePieces => "frame",
            HardwareGroup::Sample => "sample",
            HardwareGroup::Banana => "banana-frame",
            HardwareGroup::LimiterSections => "limiter",
            HardwareGroup::QuartzSpoolsGeneric => "quartz-spools-generic",
            HardwareGroup::QuartzSpoolsThick => "quartz-spools-thick",
            HardwareGroup::Umbilic => "umbilic",
            HardwareGroup::CadCoil => "cad-coils",
            HardwareGroup::GeneratedCoil => "generated-coils",
        }
    }

    /// Human-readable label used by the UI and logs.
    pub fn label(&self) -> &'static str {
        match self {
            HardwareGroup::Vessel => "Vacuum vessel",
            HardwareGroup::Shells => "Conducting shells",
            HardwareGroup::Sensors => "Sensor arrays",
            HardwareGroup::Solenoid => "Solenoid mounts",
            HardwareGroup::Remc => "REMC mounts",
            HardwareGroup::FramePieces => "Frame pieces (tray)",
            HardwareGroup::Sample => "Sample parts",
            HardwareGroup::Banana => "Banana coil frame",
            HardwareGroup::LimiterSections => "Limiter sections",
            HardwareGroup::QuartzSpoolsGeneric => "Quartz spools (generic)",
            HardwareGroup::QuartzSpoolsThick => "Quartz spools (thick)",
            HardwareGroup::Umbilic => "Umbilic circle",
            HardwareGroup::CadCoil => "CAD banana solids",
            HardwareGroup::GeneratedCoil => "Generated coils (from sim)",
        }
    }

    /// Exact GLB node names harvested for this group. Prefix-only overlay groups
    /// (`banana_coil_*`, `generated_coil_*`) return an empty exact-node list.
    pub fn exact_node_names(&self) -> &'static [&'static str] {
        match self {
            HardwareGroup::Vessel => &["vessel_large_ports", "vessel_small_ports"],
            HardwareGroup::Shells => &["shells"],
            HardwareGroup::Sensors => &["sensors_PA", "sensors_TA"],
            HardwareGroup::Solenoid => &["mounts_HFS_sol", "mounts_LFS_sol"],
            HardwareGroup::Remc => &["remc_end_flange", "remc_mid_chamber", "remc_shaft_collars"],
            HardwareGroup::FramePieces => &[
                "frame_piece_bend",
                "frame_piece_body1",
                "frame_piece_body2",
                "frame_piece_body3",
                "frame_piece_body4",
                "frame_piece_body5",
                "frame_piece_body6",
                "frame_piece_end",
            ],
            HardwareGroup::Sample => &["sample_HFS_angled", "sample_HFS_flat", "sample_LFS_angled"],
            HardwareGroup::Banana => &["banana_frame_channel", "banana_collars"],
            HardwareGroup::LimiterSections => &["limiter_sections"],
            HardwareGroup::QuartzSpoolsGeneric => &["quartz_spools_generic"],
            HardwareGroup::QuartzSpoolsThick => &["quartz_spools_thick"],
            HardwareGroup::Umbilic => &["umbilic"],
            HardwareGroup::CadCoil | HardwareGroup::GeneratedCoil => &[],
        }
    }

    /// Whether this group is part of the static hardware keep-out target set.
    pub fn is_static_hardware(&self) -> bool {
        HardwareGroup::STATIC_HARDWARE.contains(self)
    }

    /// Stable machine-readable keys for the static keep-out target set, in
    /// harvest order. This is the cross-repo SSOT projected by
    /// [`static_hardware_keys_manifest_json`].
    pub fn static_hardware_keys() -> [&'static str; HardwareGroup::STATIC_HARDWARE.len()] {
        HardwareGroup::STATIC_HARDWARE.map(|group| group.key())
    }

    /// Map a GLB node name to the owning group.
    pub fn from_node_name(name: &str) -> Option<Self> {
        if name.starts_with("banana_coil_") {
            return Some(HardwareGroup::CadCoil);
        }
        if name.starts_with("generated_coil_") {
            return Some(HardwareGroup::GeneratedCoil);
        }
        HardwareGroup::ALL
            .into_iter()
            .find(|group| group.exact_node_names().contains(&name))
    }
}

/// Repo-relative path of the checked-in static-hardware key manifest. Cross-repo
/// keep-out coverage tests read this file; the `emit_static_hardware_keys`
/// example regenerates it and a sync test guards it against drift.
pub const STATIC_HARDWARE_KEYS_MANIFEST_PATH: &str = "tools/static_hardware_keys.json";

/// Provenance string recorded in the manifest pointing back at the SSOT enum.
pub const STATIC_HARDWARE_KEYS_SOURCE: &str = "crates/core/src/hardware_targets.rs STATIC_HARDWARE";

/// On-disk shape of [`STATIC_HARDWARE_KEYS_MANIFEST_PATH`]. Projected entirely
/// from [`HardwareGroup::STATIC_HARDWARE`] so the enum stays the single source
/// of truth; nothing here is hand-authored.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StaticHardwareKeysManifest {
    pub static_hardware_keys: Vec<String>,
    pub source: String,
    pub count: usize,
}

impl StaticHardwareKeysManifest {
    /// Build the manifest from the canonical enum order.
    pub fn from_enum() -> Self {
        let keys: Vec<String> = HardwareGroup::static_hardware_keys()
            .iter()
            .map(|&key| key.to_owned())
            .collect();
        Self {
            count: keys.len(),
            static_hardware_keys: keys,
            source: STATIC_HARDWARE_KEYS_SOURCE.to_owned(),
        }
    }
}

/// Render the canonical static-hardware key manifest as the exact bytes written
/// to [`STATIC_HARDWARE_KEYS_MANIFEST_PATH`]. SSOT for the on-disk format: both
/// the `emit_static_hardware_keys` example and the drift-guard test call this,
/// so the checked-in file and the test expectation can never diverge. A trailing
/// newline keeps the file POSIX-clean and stable under `git diff`.
pub fn static_hardware_keys_manifest_json() -> String {
    let mut json = serde_json::to_string_pretty(&StaticHardwareKeysManifest::from_enum())
        .expect("StaticHardwareKeysManifest serializes to JSON");
    json.push('\n');
    json
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_targets_exclude_render_only_groups() {
        for group in HardwareGroup::STATIC_HARDWARE {
            assert!(
                group.is_static_hardware(),
                "{group:?} should be a contact target"
            );
        }
        for group in [
            HardwareGroup::Banana,
            HardwareGroup::Umbilic,
            HardwareGroup::CadCoil,
            HardwareGroup::GeneratedCoil,
        ] {
            assert!(!group.is_static_hardware(), "{group:?} should render only");
        }
        assert_eq!(
            HardwareGroup::STATIC_HARDWARE.map(|group| group.key()),
            [
                "vessel",
                "shells",
                "sensors",
                "solenoid",
                "remc",
                "frame",
                "sample",
                "limiter",
                "quartz-spools-generic",
                "quartz-spools-thick"
            ]
        );
    }

    #[test]
    fn node_mapping_covers_static_hardware_and_reference_overlays() {
        for group in HardwareGroup::STATIC_HARDWARE {
            for name in group.exact_node_names() {
                assert_eq!(HardwareGroup::from_node_name(name), Some(group));
            }
        }
        assert_eq!(
            HardwareGroup::from_node_name("banana_coil_10"),
            Some(HardwareGroup::CadCoil)
        );
        assert_eq!(
            HardwareGroup::from_node_name("generated_coil_10"),
            Some(HardwareGroup::GeneratedCoil)
        );
        // Render-only hardware still maps even though it is not a contact target.
        assert_eq!(
            HardwareGroup::from_node_name("banana_frame_channel"),
            Some(HardwareGroup::Banana)
        );
        assert!(!HardwareGroup::Banana.is_static_hardware());
        assert_eq!(
            HardwareGroup::from_node_name("umbilic"),
            Some(HardwareGroup::Umbilic)
        );
        assert!(!HardwareGroup::Umbilic.is_static_hardware());
        assert_eq!(HardwareGroup::from_node_name("missing_node"), None);
    }

    /// Repo root resolved from this crate dir (`<repo>/crates/core`).
    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("crate lives two levels under the repo root")
            .to_path_buf()
    }

    #[test]
    fn manifest_shape_matches_spec() {
        let manifest = StaticHardwareKeysManifest::from_enum();
        assert_eq!(manifest.count, 10);
        assert_eq!(manifest.count, manifest.static_hardware_keys.len());
        assert_eq!(manifest.source, STATIC_HARDWARE_KEYS_SOURCE);
        assert_eq!(
            manifest.static_hardware_keys,
            [
                "vessel",
                "shells",
                "sensors",
                "solenoid",
                "remc",
                "frame",
                "sample",
                "limiter",
                "quartz-spools-generic",
                "quartz-spools-thick",
            ]
        );
    }

    /// Fail-closed drift guard: the checked-in manifest must byte-match what the
    /// enum projects today. If a `HardwareGroup` is added to / removed from
    /// `STATIC_HARDWARE` (or a `key()` changes) without regenerating the file,
    /// this fails and tells the dev exactly how to refresh it.
    #[test]
    fn checked_in_manifest_is_in_sync_with_enum() {
        let path = repo_root().join(STATIC_HARDWARE_KEYS_MANIFEST_PATH);
        let on_disk = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "cannot read {} ({err}); regenerate it with:\n    \
                 cargo run -p hbt-clearance-core --example emit_static_hardware_keys",
                path.display()
            )
        });
        let expected = static_hardware_keys_manifest_json();
        assert_eq!(
            on_disk,
            expected,
            "{} is stale relative to HardwareGroup::STATIC_HARDWARE; regenerate it with:\n    \
             cargo run -p hbt-clearance-core --example emit_static_hardware_keys",
            path.display()
        );
    }
}
