//! Selected coil-pair view model.
//!
//! The core report owns the swept geometry. This module owns the app-facing view
//! over that report: selected coil sets, family classification, severity, cross
//! family summaries, and the single focused pair shared by UI and 3D overlays.

use bevy::prelude::*;
use hbt_clearance_core::{
    coil_pair_contacts_grouped, CoilFamily, CoilPairFamily, CoilPairSeverity, CoilSet, PairContact,
    Witness,
};
use std::collections::{HashMap, HashSet};

use crate::state::{AppParams, Coils, Interference};

pub struct CoilPairsPlugin;

impl Plugin for CoilPairsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SelectedCoils>()
            .init_resource::<FocusedCoilPair>()
            .init_resource::<HoveredCoilPair>()
            .init_resource::<CoilPairView>()
            .add_systems(Update, rebuild_coil_pair_view);
    }
}

#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectedCoils {
    ids: Vec<String>,
}

impl SelectedCoils {
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|selected| selected == id)
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    pub fn set_single(&mut self, id: String) {
        self.ids.clear();
        self.ids.push(id);
    }

    pub fn set_many(&mut self, ids: impl IntoIterator<Item = String>) {
        self.ids.clear();
        for id in ids {
            self.push_unique(id);
        }
    }

    pub fn toggle(&mut self, id: String) {
        if let Some(index) = self.ids.iter().position(|selected| selected == &id) {
            self.ids.remove(index);
        } else {
            self.ids.push(id);
        }
    }

    fn push_unique(&mut self, id: String) {
        if !self.contains(&id) {
            self.ids.push(id);
        }
    }
}

#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusedCoilPair(pub Option<CoilPairKey>);

impl FocusedCoilPair {
    pub fn set(&mut self, a: impl Into<String>, b: impl Into<String>) {
        self.0 = Some(CoilPairKey::new(a, b));
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct HoveredCoilPair(pub Option<CoilPairKey>);

impl HoveredCoilPair {
    pub fn set(&mut self, a: impl Into<String>, b: impl Into<String>) {
        self.0 = Some(CoilPairKey::new(a, b));
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CoilPairKey {
    pub a: String,
    pub b: String,
}

impl CoilPairKey {
    pub fn new(a: impl Into<String>, b: impl Into<String>) -> Self {
        let a = a.into();
        let b = b.into();
        if a <= b {
            Self { a, b }
        } else {
            Self { a: b, b: a }
        }
    }

    pub fn matches(&self, a: &str, b: &str) -> bool {
        (self.a == a && self.b == b) || (self.a == b && self.b == a)
    }
}

#[derive(Resource, Debug, Clone, Default)]
pub struct CoilPairView {
    rows: Vec<CoilPairRow>,
    family_counts: FamilyCounts,
}

impl CoilPairView {
    pub fn rows(&self) -> &[CoilPairRow] {
        &self.rows
    }

    pub fn family_counts(&self) -> FamilyCounts {
        self.family_counts
    }

    pub fn both_families_loaded(&self) -> bool {
        self.family_counts.banana > 0 && self.family_counts.umbilic > 0
    }

    pub fn cross_summary(&self) -> Option<CrossFamilySummary> {
        if !self.both_families_loaded() {
            return None;
        }
        let cross_rows = self.rows.iter().filter(|row| row.cross_type);
        summarize_cross_rows(cross_rows)
    }

    /// Every failing (hit or near) banana↔umbilic pair, worst first — hits before
    /// near-misses, deepest penetration first within hits, tightest gap first within
    /// nears (the shared [`coil_pair_row_order`], so this list, the inspector, and
    /// the matrix agree on "worst"). Empty when both families are not loaded or no
    /// cross pair fails; the HUD collision list renders one row per entry.
    pub fn failing_cross_rows(&self) -> Vec<&CoilPairRow> {
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.cross_type && row.severity != CoilPairSeverity::Clear)
            .collect();
        rows.sort_by(coil_pair_row_order);
        rows
    }

    pub fn contacts_of(&self, coil_id: &str) -> Vec<&CoilPairRow> {
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.involves(coil_id))
            .collect();
        rows.sort_by(coil_pair_row_order);
        rows
    }

    pub fn matrix_rows<'a>(&'a self, selected: &SelectedCoils) -> Vec<&'a CoilPairRow> {
        let selected: HashSet<&str> = selected.ids().iter().map(String::as_str).collect();
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| selected.contains(row.a.as_str()) && selected.contains(row.b.as_str()))
            .collect();
        rows.sort_by(coil_pair_row_order);
        rows
    }

    pub fn focused_row(&self, focus: &FocusedCoilPair) -> Option<&CoilPairRow> {
        let key = focus.0.as_ref()?;
        self.rows.iter().find(|row| key.matches(&row.a, &row.b))
    }

    pub fn pair_between(&self, a: &str, b: &str) -> Option<&CoilPairRow> {
        self.rows
            .iter()
            .find(|row| (row.a == a && row.b == b) || (row.a == b && row.b == a))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FamilyCounts {
    pub banana: usize,
    pub umbilic: usize,
}

#[derive(Debug, Clone)]
pub struct CoilPairRow {
    pub a: String,
    pub b: String,
    pub family_a: CoilFamily,
    pub family_b: CoilFamily,
    pub pair_family: CoilPairFamily,
    pub cross_type: bool,
    pub severity: CoilPairSeverity,
    pub gap_mm: f32,
    pub overlapping: bool,
    pub witness: Option<Witness>,
    /// Deepest coil↔coil penetration for an overlapping pair, in mm (the symmetric
    /// max over both sweep directions); `None` for a disjoint pair or an overlap
    /// whose regions carry no depth.
    pub depth_mm: Option<f32>,
    /// Whether [`Self::depth_mm`] is a lower bound on the true penetration rather
    /// than an exact figure; mirrors [`PairContact::depth_is_lower_bound`] (always
    /// `true` when a depth is present, `false` otherwise, since a coil envelope is
    /// never convex).
    pub lower_bound: bool,
}

impl CoilPairRow {
    pub fn key(&self) -> CoilPairKey {
        CoilPairKey::new(self.a.clone(), self.b.clone())
    }

    pub fn involves(&self, coil_id: &str) -> bool {
        self.a == coil_id || self.b == coil_id
    }

    pub fn other<'a>(&'a self, coil_id: &str) -> Option<&'a str> {
        if self.a == coil_id {
            Some(&self.b)
        } else if self.b == coil_id {
            Some(&self.a)
        } else {
            None
        }
    }

    pub fn family_of(&self, coil_id: &str) -> Option<CoilFamily> {
        if self.a == coil_id {
            Some(self.family_a)
        } else if self.b == coil_id {
            Some(self.family_b)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct CrossFamilySummary {
    pub closest: CoilPairRow,
    pub touching: usize,
    pub near: usize,
    pub total: usize,
}

fn rebuild_coil_pair_view(
    coils: Res<Coils>,
    params: Res<AppParams>,
    interference: Res<Interference>,
    mut view: ResMut<CoilPairView>,
    mut selected: ResMut<SelectedCoils>,
    mut focused: ResMut<FocusedCoilPair>,
    mut hovered: ResMut<HoveredCoilPair>,
) {
    if !coils.is_changed() && !params.is_changed() && !interference.is_changed() {
        return;
    }

    let contacts = current_pair_contacts(&coils, &params, &interference);
    *view = build_coil_pair_view(&coils.0, contacts);
    let retained_selection: Vec<_> = selected
        .ids()
        .iter()
        .filter(|id| coils.0.get(id).is_some())
        .cloned()
        .collect();
    selected.set_many(retained_selection);
    retain_existing_pair(&view, &mut focused);
    retain_existing_hover(&view, &mut hovered);
}

fn current_pair_contacts(
    coils: &Res<Coils>,
    params: &Res<AppParams>,
    interference: &Res<Interference>,
) -> Vec<PairContact> {
    if interference.is_changed() && !coils.is_changed() && !params.is_changed() {
        if let Some(report) = &interference.0 {
            return report.coil_coil.clone();
        }
    }
    // Same pair-audit rule as the swept-solid report: without the keys, this
    // synchronous fallback briefly showed the cross-design phantom pairs the
    // report would never audit, and the panel disagreed with the report it
    // was standing in for.
    coil_pair_contacts_grouped(
        &coils.0,
        &params.0,
        &crate::state::LoadedJsonDesigns::coil_audit_keys(&coils.0),
    )
}

fn retain_existing_pair(view: &CoilPairView, focused: &mut FocusedCoilPair) {
    if focused
        .0
        .as_ref()
        .is_some_and(|key| view.pair_between(&key.a, &key.b).is_none())
    {
        focused.clear();
    }
}

fn retain_existing_hover(view: &CoilPairView, hovered: &mut HoveredCoilPair) {
    if hovered
        .0
        .as_ref()
        .is_some_and(|key| view.pair_between(&key.a, &key.b).is_none())
    {
        hovered.clear();
    }
}

pub fn build_coil_pair_view(coils: &CoilSet, contacts: Vec<PairContact>) -> CoilPairView {
    let families: HashMap<&str, CoilFamily> = coils
        .iter()
        .map(|coil| (coil.id.as_str(), coil.family()))
        .collect();
    let mut family_counts = FamilyCounts::default();
    for family in families.values().copied() {
        match family {
            CoilFamily::Banana => family_counts.banana += 1,
            CoilFamily::Umbilic => family_counts.umbilic += 1,
        }
    }
    let rows = contacts
        .into_iter()
        .filter_map(|pair| classified_row(pair, &families))
        .collect();
    CoilPairView {
        rows,
        family_counts,
    }
}

fn classified_row(pair: PairContact, families: &HashMap<&str, CoilFamily>) -> Option<CoilPairRow> {
    let family_a = *families.get(pair.a.as_str())?;
    let family_b = *families.get(pair.b.as_str())?;
    let pair_family = CoilPairFamily::from_families(family_a, family_b);
    let severity = CoilPairSeverity::from_contact(&pair.contact);
    let depth_mm = pair.deepest_mm();
    let lower_bound = pair.depth_is_lower_bound();
    Some(CoilPairRow {
        a: pair.a,
        b: pair.b,
        family_a,
        family_b,
        pair_family,
        cross_type: pair_family.is_cross_type(),
        severity,
        gap_mm: pair.contact.gap_mm,
        overlapping: pair.contact.overlapping,
        witness: pair.contact.witness,
        depth_mm,
        lower_bound,
    })
}

fn summarize_cross_rows<'a>(
    rows: impl Iterator<Item = &'a CoilPairRow>,
) -> Option<CrossFamilySummary> {
    let mut total = 0;
    let mut touching = 0;
    let mut near = 0;
    let mut closest: Option<CoilPairRow> = None;
    for row in rows {
        total += 1;
        match row.severity {
            CoilPairSeverity::Hit => touching += 1,
            CoilPairSeverity::Near => near += 1,
            CoilPairSeverity::Clear => {}
        }
        if closest.as_ref().is_none_or(|current| {
            row.gap_mm < current.gap_mm
                || (row.gap_mm == current.gap_mm
                    && deeper_depth_first(row.depth_mm, current.depth_mm).is_lt())
        }) {
            closest = Some(row.clone());
        }
    }
    closest.map(|closest| CrossFamilySummary {
        closest,
        touching,
        near,
        total,
    })
}

fn coil_pair_row_order(a: &&CoilPairRow, b: &&CoilPairRow) -> std::cmp::Ordering {
    pair_rank(b.severity)
        .cmp(&pair_rank(a.severity))
        .then_with(|| b.cross_type.cmp(&a.cross_type))
        .then_with(|| a.gap_mm.total_cmp(&b.gap_mm))
        .then_with(|| deeper_depth_first(a.depth_mm, b.depth_mm))
        .then_with(|| a.a.cmp(&b.a))
        .then_with(|| a.b.cmp(&b.b))
}

/// Order two coil-pair penetration depths deepest-first, treating an absent depth
/// as shallowest (`None` sorts last). Coil-pair gap ties resolve through this so an
/// overlapping pair burying deeper into its neighbour ranks ahead of a shallower
/// overlap that shares `gap_mm == 0.0`.
fn deeper_depth_first(a: Option<f32>, b: Option<f32>) -> std::cmp::Ordering {
    b.unwrap_or(f32::NEG_INFINITY)
        .total_cmp(&a.unwrap_or(f32::NEG_INFINITY))
}

fn pair_rank(severity: CoilPairSeverity) -> u8 {
    match severity {
        CoilPairSeverity::Clear => 0,
        CoilPairSeverity::Near => 1,
        CoilPairSeverity::Hit => 2,
    }
}

pub fn family_glyph(family: CoilFamily) -> &'static str {
    match family {
        CoilFamily::Banana => "■",
        CoilFamily::Umbilic => "□",
    }
}

pub fn family_label(family: CoilFamily) -> &'static str {
    match family {
        CoilFamily::Banana => "banana",
        CoilFamily::Umbilic => "umbilic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::{Coil, Contact, ContactRegion, Frame, InterferenceReport, Params};

    fn frames(count: usize) -> Vec<Frame> {
        vec![
            Frame {
                tangent: [1.0, 0.0, 0.0],
                radial: [0.0, 1.0, 0.0],
                tangential: [0.0, 0.0, 1.0],
            };
            count
        ]
    }

    fn coil(id: &str, family: CoilFamily) -> Coil {
        let points = vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.2, 0.0, 0.0]];
        match family {
            CoilFamily::Banana => Coil::new(id.to_string(), points),
            CoilFamily::Umbilic => Coil {
                id: id.to_string(),
                frames: Some(frames(points.len())),
                points,
                section: None,
            },
        }
    }

    fn pair(a: &str, b: &str, gap_mm: f32, overlapping: bool) -> PairContact {
        PairContact {
            a: a.to_string(),
            b: b.to_string(),
            contact: Contact {
                gap_mm,
                witness: None,
                overlapping,
            },
            regions: Vec::new(),
        }
    }

    /// An overlapping pair carrying a single region of the given penetration depth,
    /// the shape [`coil_pair_contacts_from_trimeshes`] emits for a real hit.
    fn overlapping_pair(a: &str, b: &str, depth_mm: f32) -> PairContact {
        PairContact {
            a: a.to_string(),
            b: b.to_string(),
            contact: Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            regions: vec![ContactRegion {
                representative: [0.0, 0.0, 0.0],
                deepest_mm: Some(depth_mm),
            }],
        }
    }

    fn report(contacts: Vec<PairContact>) -> InterferenceReport {
        InterferenceReport {
            degraded: Vec::new(),
            coil_coil: contacts,
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: f32::INFINITY,
            cc_min_pair: [String::new(), String::new()],
            vessel_min_mm: f32::INFINITY,
            shell_min_mm: f32::INFINITY,
        }
    }

    #[test]
    fn view_classifies_cross_type_pairs_and_summary_counts() {
        let coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("banana_b", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![
                pair("banana_a", "banana_b", 10.0, false),
                pair("banana_a", "umbilic_a", 0.0, true),
                pair("banana_b", "umbilic_a", 3.0, false),
            ],
        );

        assert_eq!(view.family_counts().banana, 2);
        assert_eq!(view.family_counts().umbilic, 1);
        let summary = view.cross_summary().expect("both families loaded");
        assert_eq!(summary.total, 2);
        assert_eq!(summary.touching, 1);
        assert_eq!(summary.near, 1);
        assert_eq!(summary.closest.a, "banana_a");
        assert_eq!(summary.closest.b, "umbilic_a");
    }

    #[test]
    fn failing_cross_rows_list_worst_first_and_skip_clear_and_intra_family() {
        let coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("banana_b", CoilFamily::Banana),
            coil("banana_c", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![
                // Intra-family hit: never a cross row, however severe.
                pair("banana_a", "banana_b", 0.0, true),
                // Cross near-miss, cross deep hit, cross shallow hit, cross clear.
                pair("banana_a", "umbilic_a", 3.0, false),
                overlapping_pair("banana_b", "umbilic_a", 4.0),
                overlapping_pair("banana_c", "umbilic_a", 1.0),
            ],
        );

        let rows = view.failing_cross_rows();
        let order: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| (row.a.as_str(), row.b.as_str()))
            .collect();
        // Hits before the near-miss, deeper penetration first within the hits; the
        // intra-family hit and any clear cross pair are absent.
        assert_eq!(
            order,
            vec![
                ("banana_b", "umbilic_a"),
                ("banana_c", "umbilic_a"),
                ("banana_a", "umbilic_a"),
            ]
        );
        assert!(rows.iter().all(|row| row.cross_type));
    }

    #[test]
    fn selected_matrix_filters_to_intra_selection_pairs() {
        let coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("banana_b", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![
                pair("banana_a", "banana_b", 10.0, false),
                pair("banana_a", "umbilic_a", 0.0, true),
                pair("banana_b", "umbilic_a", 3.0, false),
            ],
        );
        let mut selected = SelectedCoils::default();
        selected.set_many(["banana_a".to_string(), "umbilic_a".to_string()]);

        let rows = view.matrix_rows(&selected);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].a, "banana_a");
        assert_eq!(rows[0].b, "umbilic_a");
    }

    #[test]
    fn selected_coils_toggle_preserves_order_and_deduplicates() {
        let mut selected = SelectedCoils::default();

        selected.toggle("a".to_string());
        selected.toggle("b".to_string());
        selected.toggle("a".to_string());
        selected.toggle("a".to_string());

        assert_eq!(selected.ids(), &["b".to_string(), "a".to_string()]);
    }

    #[test]
    fn rebuild_uses_current_coils_when_report_is_stale() {
        let current_coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let mut app = App::new();
        app.insert_resource(Coils(current_coils))
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Interference(Some(report(vec![pair(
                "banana_a", "stale_b", 0.0, true,
            )]))))
            .insert_resource(CoilPairView::default())
            .insert_resource(SelectedCoils::default())
            .insert_resource(FocusedCoilPair::default())
            .insert_resource(HoveredCoilPair::default())
            .add_systems(Update, rebuild_coil_pair_view);

        app.update();

        let view = app.world().resource::<CoilPairView>();
        assert_eq!(view.rows().len(), 1);
        assert!(view.pair_between("banana_a", "umbilic_a").is_some());
        assert!(view.pair_between("banana_a", "stale_b").is_none());
    }

    #[test]
    fn rebuild_drops_selection_focus_and_hover_for_missing_pairs() {
        let current_coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let mut selected = SelectedCoils::default();
        selected.set_many(["banana_a".to_string(), "stale_b".to_string()]);
        let mut focused = FocusedCoilPair::default();
        focused.set("banana_a", "stale_b");
        let mut hovered = HoveredCoilPair::default();
        hovered.set("banana_a", "stale_b");
        let mut app = App::new();
        app.insert_resource(Coils(current_coils))
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Interference(Some(report(vec![pair(
                "banana_a", "stale_b", 0.0, true,
            )]))))
            .insert_resource(CoilPairView::default())
            .insert_resource(selected)
            .insert_resource(focused)
            .insert_resource(hovered)
            .add_systems(Update, rebuild_coil_pair_view);

        app.update();

        assert_eq!(
            app.world().resource::<SelectedCoils>().ids(),
            &["banana_a".to_string()]
        );
        assert_eq!(app.world().resource::<FocusedCoilPair>().0, None);
        assert_eq!(app.world().resource::<HoveredCoilPair>().0, None);
    }

    /// Fails against the old row: a pre-depth `CoilPairRow` had no `depth_mm` /
    /// `lower_bound`, so an overlapping pair's penetration never reached the view and
    /// the max over both regions (`4.2`, not the first `1.0`) was unobservable.
    #[test]
    fn classified_row_carries_deepest_pair_penetration() {
        let families = HashMap::from([
            ("banana_a", CoilFamily::Banana),
            ("umbilic_a", CoilFamily::Umbilic),
        ]);
        let pair = PairContact {
            a: "banana_a".to_string(),
            b: "umbilic_a".to_string(),
            contact: Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            regions: vec![
                ContactRegion {
                    representative: [0.0, 0.0, 0.0],
                    deepest_mm: Some(1.0),
                },
                ContactRegion {
                    representative: [1.0, 0.0, 0.0],
                    deepest_mm: Some(4.2),
                },
            ],
        };

        let row = classified_row(pair, &families).expect("both coils are known families");

        assert_eq!(row.depth_mm, Some(4.2));
        assert!(row.lower_bound);
    }

    /// Fails against the old closest pick: it compared `gap_mm` only, so two
    /// overlapping cross-family pairs both at `gap_mm == 0.0` tied and the first seen
    /// (the shallower `banana_a`) won arbitrarily; depth now breaks the tie toward the
    /// deeper penetration.
    #[test]
    fn cross_summary_closest_prefers_deeper_overlap_on_equal_gap() {
        let coils = CoilSet::from_coils(vec![
            coil("banana_a", CoilFamily::Banana),
            coil("banana_b", CoilFamily::Banana),
            coil("umbilic_a", CoilFamily::Umbilic),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![
                overlapping_pair("banana_a", "umbilic_a", 1.0),
                overlapping_pair("banana_b", "umbilic_a", 8.0),
            ],
        );

        let summary = view.cross_summary().expect("both families loaded");

        assert_eq!(summary.closest.a, "banana_b");
        assert_eq!(summary.closest.b, "umbilic_a");
        assert_eq!(summary.closest.depth_mm, Some(8.0));
    }
}
