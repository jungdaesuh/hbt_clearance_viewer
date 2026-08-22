//! What moved when the banana section stopped being a rectangle.
//!
//! `SectionShape::MeasuredStep52mm` replaces the parametric 52.5564 × 13.0821 mm
//! U-channel with the outline actually measured from the corrected 52 mm
//! customer sweep — fillets, stepped leg feet, the outboard boss where it was
//! cut, and the nine accessory solids that bolt to the coil. That is a
//! deliberate behaviour change: **clearance numbers follow the render, by
//! design**, so every coil↔coil figure produced before it is at a different
//! shape and is not comparable.
//!
//! This example is the receipt for that change. It runs the same coils through
//! both shapes and prints the per-pair delta, so the size of the move is a
//! measured number rather than an assertion, and so a reviewer can see *which*
//! pairs moved and in which direction.
//!
//! Also reports build cost, because the measured shape is not free: it sweeps a
//! far denser ring than the 8-vertex parametric channel.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example section_shape_delta -- \
//!     <raw-boozer.json | viewer-artifact.json>

use std::time::Instant;

use hbt_clearance_core::{
    basis_displacement_mm, coil_assembly_from_params_framed, coil_frames, coil_pair_contacts,
    decode_boozer_surface_json, interpenetrating_accessories, parse_boozer_render_artifact,
    BoozerRenderArtifact, CoilSet, Params, SectionShape, MEASURED,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("section_shape_delta: {error}");
        std::process::exit(1);
    }
}

/// Accept either a raw Boozer-surface JSON or an already-converted viewer
/// artifact, so the example can be pointed at whatever the user has to hand.
fn load(text: &str, name: &str) -> Result<BoozerRenderArtifact, Box<dyn std::error::Error>> {
    match parse_boozer_render_artifact(text) {
        Ok(artifact) => Ok(artifact),
        Err(artifact_error) => decode_boozer_surface_json(text, name).map_err(|raw_error| {
            format!("not a viewer artifact ({artifact_error}) and not raw Boozer ({raw_error})")
                .into()
        }),
    }
}

fn report(coils: &CoilSet, params: &Params, label: &str) -> Vec<(String, String, f32)> {
    let start = Instant::now();
    let triangles: usize = coils
        .iter()
        .map(|c| coil_assembly_from_params_framed(c, params).indices.len() / 3)
        .sum();
    let build = start.elapsed();

    let start = Instant::now();
    let contacts = coil_pair_contacts(coils, params);
    let query = start.elapsed();

    println!(
        "{label}: {triangles} triangles over {} coils, build {:.2} s, pair queries {:.2} s",
        coils.iter().count(),
        build.as_secs_f64(),
        query.as_secs_f64()
    );
    contacts
        .into_iter()
        .map(|c| (c.a.clone(), c.b.clone(), c.contact.gap_mm))
        .collect()
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("missing <raw-boozer.json | viewer-artifact.json> argument")?;
    let text = std::fs::read_to_string(&path)?;
    let name = std::path::Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("input.json");

    let artifact = load(&text, name)?;
    let coils = artifact.to_coil_set();
    let measured = artifact.to_params();
    let parametric = Params {
        section_shape: SectionShape::Parametric,
        ..measured.clone()
    };

    println!("input: {name}");
    println!(
        "section: {:.4} x {:.4} mm, table {} stations x {} verts",
        measured.bracket_w_mm,
        measured.bracket_d_mm,
        MEASURED.stations().len(),
        MEASURED.vertex_count()
    );

    // Two ways the replay can be wrong without the numbers looking wrong. Both
    // are properties of *this* input against *this* table, so they belong in the
    // receipt rather than in a doc comment.
    let table_r0 = MEASURED.frame_winding_r0_m();
    println!(
        "basis: table measured at winding_r0 = {table_r0:.4} m, this input sweeps at {:.4} m",
        measured.winding_r0
    );
    for coil in coils.iter().filter(|c| !c.is_umbilic()).take(1) {
        let shift = basis_displacement_mm(&MEASURED, &coil.points, measured.winding_r0);
        println!(
            "       => section rotated by up to {shift:.4} mm vs. the measured basis{}",
            if shift > 0.29 {
                "  (exceeds the table's own ring fidelity)"
            } else {
                ""
            }
        );
    }
    for coil in coils.iter().filter(|c| !c.is_umbilic()) {
        let fr = coil_frames(coil, measured.winding_r0);
        let clash = interpenetrating_accessories(&MEASURED, &coil.points, &fr);
        if !clash.is_empty() {
            println!(
                "WARNING {}: accessories replayed into the conductor {clash:?} \
                 (name, penetrating vertices). The fused solid self-intersects there, \
                 so its penetration depths are not trustworthy.",
                coil.id
            );
        }
    }
    println!();

    let before = report(&coils, &parametric, "parametric");
    let after = report(&coils, &measured, "measured  ");

    if measured.section_shape != SectionShape::MeasuredStep52mm {
        println!(
            "\nNOTE: this input resolves to {:?}, so both runs are the same shape \
             and every delta below is zero by construction.",
            measured.section_shape
        );
    }

    println!(
        "\n{:<22} {:<22} {:>12} {:>12} {:>10}",
        "coil A", "coil B", "parametric", "measured", "delta"
    );
    let mut worst: Option<(String, String, f32)> = None;
    for ((a, b, gap_before), (_, _, gap_after)) in before.iter().zip(&after) {
        let delta = gap_after - gap_before;
        if delta.abs() >= 0.0005 {
            println!("{a:<22} {b:<22} {gap_before:>12.4} {gap_after:>12.4} {delta:>+10.4}");
        }
        if worst.as_ref().is_none_or(|(_, _, d)| delta.abs() > d.abs()) {
            worst = Some((a.clone(), b.clone(), delta));
        }
    }

    let min_before = before.iter().map(|(_, _, g)| *g).fold(f32::MAX, f32::min);
    let min_after = after.iter().map(|(_, _, g)| *g).fold(f32::MAX, f32::min);
    println!(
        "\ncc_min: {min_before:.4} mm parametric -> {min_after:.4} mm measured ({:+.4} mm)",
        min_after - min_before
    );
    if let Some((a, b, delta)) = worst {
        println!("largest per-pair move: {a} <-> {b} {delta:+.4} mm");
    }
    println!(
        "\nA negative move means the measured coil is closer than the rectangle said. \
         The measured outline is the real hardware, so it is the number to trust; the \
         rectangle is not a conservative bound on it in either direction, because it \
         both over-covers the channel mouth and under-covers the boss and clamps."
    );
    Ok(())
}
