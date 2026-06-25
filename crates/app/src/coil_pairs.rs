//! Selected coil-pair view model.
//!
//! The core report owns the swept geometry. This module owns the app-facing view
//! over that report: selected coil sets, family classification, severity, cross
//! family summaries, and the single focused pair shared by UI and 3D overlays.

use bevy::prelude::*;
use hbt_clearance_core::{
    coil_pair_contacts, CoilFamily, CoilPairFamily, CoilPairSeverity, CoilSet, PairContact, Witness,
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
    coil_pair_contacts(&coils.0, &params.0)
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
        if closest
            .as_ref()
            .is_none_or(|current| row.gap_mm < current.gap_mm)
        {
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
        .then_with(|| a.a.cmp(&b.a))
        .then_with(|| a.b.cmp(&b.b))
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
    use hbt_clearance_core::{Coil, Contact, Frame, InterferenceReport, Params};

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
        }
    }

    fn report(contacts: Vec<PairContact>) -> InterferenceReport {
        InterferenceReport {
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
}
