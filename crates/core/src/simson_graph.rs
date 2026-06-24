//! Shared helpers for dependency-free reads of Simsopt/SIMSON JSON graphs.

use serde_json::Value;
use std::collections::HashMap;
use std::fmt;

#[derive(Debug)]
pub(crate) enum SimsonGraphError {
    NotSimsonGraph,
    DanglingReference(String),
    MissingField { class: String, field: String },
    MalformedField { class: String, field: String },
    NoBiotSavart,
}

impl fmt::Display for SimsonGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSimsonGraph => {
                write!(f, "not a SIMSON graph: missing 'simsopt_objs' object table")
            }
            Self::DanglingReference(id) => write!(f, "dangling graph reference '{id}'"),
            Self::MissingField { class, field } => {
                write!(f, "{class} node is missing required field '{field}'")
            }
            Self::MalformedField { class, field } => {
                write!(f, "{class} node has malformed field '{field}'")
            }
            Self::NoBiotSavart => write!(f, "graph contains no BiotSavart node"),
        }
    }
}

impl std::error::Error for SimsonGraphError {}

/// The SIMSON object graph: a flat `id -> node` table with `$type: ref` edges.
pub(crate) struct Graph<'a> {
    objs: &'a serde_json::Map<String, Value>,
    root: &'a Value,
}

impl<'a> Graph<'a> {
    pub(crate) fn new(root: &'a Value) -> Result<Self, SimsonGraphError> {
        let objs = root
            .get("simsopt_objs")
            .and_then(Value::as_object)
            .ok_or(SimsonGraphError::NotSimsonGraph)?;
        Ok(Self { objs, root })
    }

    #[cfg(test)]
    pub(crate) fn object(&self, id: &str) -> Option<&'a Value> {
        self.objs.get(id)
    }

    pub(crate) fn node_by_class(&self, class: &str) -> Option<&'a Value> {
        self.objs
            .values()
            .find(|node| node.get("@class").and_then(Value::as_str) == Some(class))
    }

    pub(crate) fn nodes_by_class(&self, class: &str) -> Vec<&'a Value> {
        self.objs
            .values()
            .filter(|node| node.get("@class").and_then(Value::as_str) == Some(class))
            .collect()
    }

    /// Resolve a value that may be a `{"$type":"ref","value":id}` edge into the
    /// node it points at; pass other values through unchanged.
    pub(crate) fn deref(&self, value: &'a Value) -> Result<&'a Value, SimsonGraphError> {
        if value.get("$type").and_then(Value::as_str) == Some("ref") {
            let id = value
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| SimsonGraphError::DanglingReference("<missing id>".to_string()))?;
            let node = self
                .objs
                .get(id)
                .ok_or_else(|| SimsonGraphError::DanglingReference(id.to_string()))?;
            return self.deref(node);
        }
        Ok(value)
    }

    /// A required field of a node, with a class-tagged error if absent.
    pub(crate) fn field(
        &self,
        node: &'a Value,
        class: &str,
        name: &str,
    ) -> Result<&'a Value, SimsonGraphError> {
        node.get(name)
            .ok_or_else(|| SimsonGraphError::MissingField {
                class: class.to_string(),
                field: name.to_string(),
            })
    }

    /// The single `BiotSavart` node carrying the coil list.
    pub(crate) fn biot_savart(&self) -> Result<&'a Value, SimsonGraphError> {
        self.node_by_class("BiotSavart")
            .ok_or(SimsonGraphError::NoBiotSavart)
    }

    /// Numeric data of a numpy-array node `{"@class":"array","data":[...]}` or a
    /// bare JSON array.
    pub(crate) fn f64_array(
        &self,
        value: &'a Value,
        class: &str,
        field: &str,
    ) -> Result<Vec<f64>, SimsonGraphError> {
        let value = self.deref(value)?;
        let array = if value.get("@class").and_then(Value::as_str) == Some("array") {
            value.get("data")
        } else {
            Some(value)
        };
        array
            .and_then(Value::as_array)
            .ok_or_else(|| SimsonGraphError::MalformedField {
                class: class.to_string(),
                field: field.to_string(),
            })?
            .iter()
            .map(|x| {
                x.as_f64().ok_or_else(|| SimsonGraphError::MalformedField {
                    class: class.to_string(),
                    field: field.to_string(),
                })
            })
            .collect()
    }

    /// A node's degrees of freedom keyed by simsopt name (`rc(0,0)`, `x(1,2)`,
    /// …). Reading by name keeps the decode robust to dof ordering.
    pub(crate) fn dofs_by_name(
        &self,
        node: &'a Value,
        class: &str,
    ) -> Result<HashMap<String, f64>, SimsonGraphError> {
        let dofs = self.deref(self.field(node, class, "dofs")?)?;
        let names = self
            .field(dofs, "DOFs", "names")?
            .as_array()
            .ok_or_else(|| SimsonGraphError::MalformedField {
                class: "DOFs".to_string(),
                field: "names".to_string(),
            })?;
        let x = self.f64_array(self.field(dofs, "DOFs", "x")?, "DOFs", "x")?;
        names
            .iter()
            .zip(x)
            .map(|(name, value)| {
                let name = name
                    .as_str()
                    .ok_or_else(|| SimsonGraphError::MalformedField {
                        class: "DOFs".to_string(),
                        field: "names".to_string(),
                    })?;
                Ok((name.to_string(), value))
            })
            .collect()
    }

    /// Symmetry-unwrapped base-curve class: chase `RotatedCurve.curve` to the
    /// underlying geometric curve and return its `@class`.
    pub(crate) fn base_curve_class(&self, value: &'a Value) -> Result<&'a str, SimsonGraphError> {
        let node = self.deref(value)?;
        let class = node.get("@class").and_then(Value::as_str).ok_or_else(|| {
            SimsonGraphError::MalformedField {
                class: "Curve".to_string(),
                field: "@class".to_string(),
            }
        })?;
        if class == "RotatedCurve" {
            return self.base_curve_class(self.field(node, "RotatedCurve", "curve")?);
        }
        Ok(class)
    }

    /// Class of the saved primary object for HUD/provenance labels.
    pub(crate) fn primary_object_class(&self) -> &str {
        for class in [
            "BoozerSurfaceFiniteI",
            "BoozerSurface",
            "SurfaceXYZTensorFourier",
        ] {
            if self.node_by_class(class).is_some() {
                return class;
            }
        }
        self.root
            .get("@class")
            .and_then(Value::as_str)
            .unwrap_or("SIMSON")
    }
}

/// Replace JSON-illegal `Infinity` / `-Infinity` / `NaN` value tokens with
/// `0.0` so `serde_json` can parse Simsopt graphs. Tokens inside strings are
/// left untouched.
pub(crate) fn sanitize_non_finite(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if in_string {
            if c == '\\' {
                let mut chars = rest.chars();
                chars.next();
                if let Some(escaped) = chars.next() {
                    out.push('\\');
                    out.push(escaped);
                    rest = &rest['\\'.len_utf8() + escaped.len_utf8()..];
                    continue;
                }
            }
            if c == '"' {
                in_string = false;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            rest = &rest[1..];
            continue;
        }
        if let Some(stripped) = rest
            .strip_prefix("-Infinity")
            .or_else(|| rest.strip_prefix("Infinity"))
            .or_else(|| rest.strip_prefix("NaN"))
        {
            out.push_str("0.0");
            rest = stripped;
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// A required scalar field as `f64` (accepts JSON integers and floats).
pub(crate) fn as_f64(node: &Value, class: &str, name: &str) -> Result<f64, SimsonGraphError> {
    node.get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| SimsonGraphError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

pub(crate) fn as_u64(node: &Value, class: &str, name: &str) -> Result<u64, SimsonGraphError> {
    node.get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| SimsonGraphError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

pub(crate) fn as_i64(node: &Value, class: &str, name: &str) -> Result<i64, SimsonGraphError> {
    node.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| SimsonGraphError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

pub(crate) fn as_bool(node: &Value, class: &str, name: &str) -> Result<bool, SimsonGraphError> {
    node.get(name)
        .and_then(Value::as_bool)
        .ok_or_else(|| SimsonGraphError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

/// Parse the parenthesized indices out of a Simsopt DOF name such as
/// `rc(1,-2)` or `x(8,12)`.
pub(crate) fn parse_parenthesized_indices(name: &str) -> Option<(i64, i64)> {
    let inner = name.split_once('(')?.1.strip_suffix(')')?;
    let (m, n) = inner.split_once(',')?;
    Some((m.trim().parse().ok()?, n.trim().parse().ok()?))
}
