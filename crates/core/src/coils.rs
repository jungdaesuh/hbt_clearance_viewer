use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use std::fmt;

/// A point on a coil centerline, `[x, y, z]` in metres. `f64` (not `f32`) so the
/// engine reproduces the JavaScript reference bit-for-bit — JS numbers are f64.
pub type Point = [f64; 3];

/// One coil: an identifier and its ordered, closed centerline polyline.
#[derive(Debug, Clone, PartialEq)]
pub struct Coil {
    pub id: String,
    pub points: Vec<Point>,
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
                    coils.push(Coil { id, points });
                }
                Ok(CoilSet { coils })
            }
        }

        deserializer.deserialize_map(CoilSetVisitor)
    }
}
