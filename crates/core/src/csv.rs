use crate::coils::{Coil, CoilSet, Point};
use std::collections::HashMap;
use std::fmt;

/// Result of parsing a coil CSV: the coils (in first-seen order) and the raw
/// `#key: value` metadata header, in file order. Apply the metadata to a
/// [`crate::Params`] with [`crate::Params::apply_meta`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCsv {
    pub coils: CoilSet,
    pub meta: Vec<(String, String)>,
}

/// Why a coil CSV could not be turned into a usable coil set. CSV is external
/// input, so failures are explicit rather than defined away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvParseError {
    /// No row produced a finite `(x, y, z)` — an empty file or wrong format.
    NoCoils,
}

impl fmt::Display for CsvParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CsvParseError::NoCoils => f.write_str("no coils parsed from CSV"),
        }
    }
}

impl std::error::Error for CsvParseError {}

/// Parse a coil-centerline CSV, mirroring the viewer's `parseCSV`.
///
/// Accepts three column conventions, in priority order:
/// 1. `x_m, y_m, z_m` columns (+ optional `coil_id`) — the canonical export;
/// 2. `x, y, z` columns (+ optional `coil_id`);
/// 3. bare numeric rows — `coil_id, x, y, z` if ≥4 columns, else a single coil
///    of `x, y, z` triples.
///
/// `#key: value` lines are collected as metadata. Rows whose coordinates do not
/// all parse as finite numbers are skipped (a malformed cell drops its row
/// rather than silently reading as zero).
///
/// Two intentional divergences from the JS reference on malformed input, both
/// chosen because Rust's drop/empty behaviour is the safer documented outcome:
/// - If the `coil_id` column index exceeds a short data row's width, the missing
///   cell reads as `""`, so those points group under the empty-string id. JS
///   would index past the array and stringify `undefined` to `"undefined"`.
/// - A non-decimal numeric cell such as the hex literal `"0x10"` fails `f64`
///   parsing, becomes `NaN`, and so drops its row by the same "malformed cell
///   drops its row" rule above. JS `Number("0x10")` would coerce it to 16.
pub fn parse_coil_csv(text: &str) -> Result<ParsedCsv, CsvParseError> {
    let mut meta: Vec<(String, String)> = Vec::new();
    let mut header: Option<HashMap<String, usize>> = None;

    // First-seen coil order, with an id→slot index for O(1) point appends.
    let mut coils: Vec<Coil> = Vec::new();
    let mut slot: HashMap<String, usize> = HashMap::new();

    for raw in text.split('\n') {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some((key, value)) = rest.split_once(':') {
                meta.push((key.trim().to_string(), value.trim().to_string()));
            }
            continue;
        }

        let parts: Vec<&str> = line.split(',').collect();

        // The first non-comment line containing a letter is the header row.
        if header.is_none() && line.chars().any(|c| c.is_ascii_alphabetic()) {
            let cols = parts
                .iter()
                .enumerate()
                .map(|(i, h)| (h.trim().to_ascii_lowercase(), i))
                .collect();
            header = Some(cols);
            continue;
        }

        let cols = header.as_ref();
        let col = |name: &str| cols.and_then(|c| c.get(name).copied());
        let cell = |i: usize| parts.get(i).map(|s| s.trim()).unwrap_or("");
        let num = |i: usize| cell(i).parse::<f64>().unwrap_or(f64::NAN);
        let coil_id_at = || col("coil_id").unwrap_or(0);

        let (id, point): (String, Point) = if let Some(xi) = col("x_m") {
            let (yi, zi) = (col("y_m").unwrap_or(xi + 1), col("z_m").unwrap_or(xi + 2));
            (cell(coil_id_at()).to_string(), [num(xi), num(yi), num(zi)])
        } else if let Some(xi) = col("x") {
            let (yi, zi) = (col("y").unwrap_or(xi + 1), col("z").unwrap_or(xi + 2));
            (cell(coil_id_at()).to_string(), [num(xi), num(yi), num(zi)])
        } else if parts.len() >= 4 {
            (cell(0).to_string(), [num(1), num(2), num(3)])
        } else {
            ("1".to_string(), [num(0), num(1), num(2)])
        };

        if !point.iter().all(|v| v.is_finite()) {
            continue;
        }

        match slot.get(&id) {
            Some(&i) => coils[i].points.push(point),
            None => {
                slot.insert(id.clone(), coils.len());
                coils.push(Coil {
                    id,
                    points: vec![point],
                });
            }
        }
    }

    if coils.is_empty() {
        return Err(CsvParseError::NoCoils);
    }
    Ok(ParsedCsv {
        coils: CoilSet::from_coils(coils),
        meta,
    })
}
