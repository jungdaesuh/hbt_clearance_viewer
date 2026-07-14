use crate::geom::{Frame, UmbilicSection};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use std::fmt;

/// A point on a coil centerline, `[x, y, z]` in metres. `f64` (not `f32`) so the
/// engine reproduces the JavaScript reference bit-for-bit — JS numbers are f64.
pub type Point = [f64; 3];

/// One coil: an identifier, its ordered closed centerline polyline, and an
/// optional per-point cross-section [`Frame`] supplied with the design.
///
/// `frames` is the single source of truth for *how this coil's cross-section is
/// oriented*. When `None` (the common case — CSV coils, banana Boozer coils) the
/// sweep falls back to the winding-axis frame derived from the centerline and the
/// active winding radius via [`crate::geom::coil_frames`]. When `Some` (umbilic
/// coils, which ship their own design frame) that supplied frame is used verbatim,
/// so the rendered pack and the swept clearance envelope follow the design's true
/// orientation instead of a torus-fit approximation. One [`Frame`] per centerline
/// point, in centerline order; a present `frames` always has `frames.len() ==
/// points.len()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Coil {
    pub id: String,
    pub points: Vec<Point>,
    pub frames: Option<Vec<Frame>>,
    /// The umbilic cross-section swept along this coil, decoded from its file's
    /// `#UMBILIC_SECTION` header. `Some` only for umbilic coils that carry one;
    /// `None` for banana coils and for umbilic coils whose file predates the header
    /// (those fall back to the legacy jacket in [`crate::geom`]). Independent of the
    /// [`Coil::frames`] family tag: an umbilic coil always has `frames`, but may or
    /// may not carry an explicit `section`.
    pub section: Option<UmbilicSection>,
}

/// Coil source family for selection and coil↔coil classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoilFamily {
    Banana,
    Umbilic,
}

/// Whether a coil pair stays within one family or crosses banana↔umbilic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoilPairFamily {
    SameType(CoilFamily),
    CrossType,
}

impl CoilFamily {
    pub fn from_coil(coil: &Coil) -> Self {
        coil.family()
    }
}

impl CoilPairFamily {
    pub fn from_families(a: CoilFamily, b: CoilFamily) -> Self {
        if a == b {
            Self::SameType(a)
        } else {
            Self::CrossType
        }
    }

    pub fn is_cross_type(self) -> bool {
        matches!(self, Self::CrossType)
    }
}

impl Coil {
    /// A coil with no supplied design frame: its cross-section sweep uses the
    /// winding-axis frame computed from the centerline and the active winding
    /// radius. The constructor for every frame-less source (CSV, banana Boozer
    /// centerlines, tests); umbilic coils set `frames` directly.
    pub fn new(id: String, points: Vec<Point>) -> Self {
        Self {
            id,
            points,
            frames: None,
            section: None,
        }
    }

    /// `true` for supplied-frame umbilic coils; `false` for frame-less banana coils.
    pub fn is_umbilic(&self) -> bool {
        self.frames.is_some()
    }

    /// Family classification derived from the frame SSOT.
    pub fn family(&self) -> CoilFamily {
        if self.is_umbilic() {
            CoilFamily::Umbilic
        } else {
            CoilFamily::Banana
        }
    }
}

/// An ordered set of coils.
///
/// Order is first-seen order (CSV row order / JSON key order) and is preserved
/// deliberately: the clearance engine iterates coils in this order, so the
/// reported nearest-pair and per-coil neighbour tie-breaks match the reference
/// viewer. Display layers that want a sorted list sort their own view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoilSet {
    coils: Vec<Coil>,
}

impl CoilSet {
    /// Wrap coils in their intended iteration order.
    pub fn from_coils(coils: Vec<Coil>) -> Self {
        Self { coils }
    }

    pub fn len(&self) -> usize {
        self.coils.len()
    }

    pub fn is_empty(&self) -> bool {
        self.coils.is_empty()
    }

    /// Coils in first-seen order.
    pub fn iter(&self) -> std::slice::Iter<'_, Coil> {
        self.coils.iter()
    }

    /// The coil with the given id, if present.
    pub fn get(&self, id: &str) -> Option<&Coil> {
        self.coils.iter().find(|c| c.id == id)
    }
}

/// Deserialize from a JSON object `{ "<id>": [[x,y,z], …], … }`, preserving key
/// order (serde_json yields map entries in document order). This is the same
/// shape the reference viewer inlines as `COILS`.
impl<'de> Deserialize<'de> for CoilSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CoilSetVisitor;

        impl<'de> Visitor<'de> for CoilSetVisitor {
            type Value = CoilSet;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of coil id to an array of [x, y, z] points")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<CoilSet, M::Error> {
                let mut coils = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((id, points)) = map.next_entry::<String, Vec<Point>>()? {
                    coils.push(Coil::new(id, points));
                }
                Ok(CoilSet { coils })
            }
        }

        deserializer.deserialize_map(CoilSetVisitor)
    }
}
