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

    /// Hardware targets loaded coils must not collide with. `Banana` is the
    /// existing frame/collar hardware from the assembly GLB, not the yellow CAD
    /// banana coil overlay. The limiter sections and the two quartz-spool rings are
    /// Vectorworks STEP parts spliced in by `tools/add_spools_to_assembly.py`. CAD/
    /// generated coil overlays and the `Umbilic` part are rendered for context only
    /// and are intentionally excluded from the contact set.
    pub const STATIC_HARDWARE: [HardwareGroup; 11] = [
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

    /// Whether this group is part of the static hardware keep-out target set. The
    /// two coil-overlay layers (`CadCoil`, `GeneratedCoil`) and the context-only
    /// `Umbilic` part render but are never contact targets.
    pub fn is_static_hardware(&self) -> bool {
        !matches!(
            self,
            HardwareGroup::CadCoil | HardwareGroup::GeneratedCoil | HardwareGroup::Umbilic
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_targets_exclude_reference_overlays_and_umbilic() {
        for group in HardwareGroup::ALL {
            assert_eq!(
                group.is_static_hardware(),
                !matches!(
                    group,
                    HardwareGroup::CadCoil | HardwareGroup::GeneratedCoil | HardwareGroup::Umbilic
                )
            );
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
                "banana-frame",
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
        // The umbilic still maps (so it renders) even though it is not a contact target.
        assert_eq!(
            HardwareGroup::from_node_name("umbilic"),
            Some(HardwareGroup::Umbilic)
        );
        assert!(!HardwareGroup::Umbilic.is_static_hardware());
        assert_eq!(HardwareGroup::from_node_name("missing_node"), None);
    }
}
