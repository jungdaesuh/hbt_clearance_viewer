//! Emit a banana cage's swept U-channel casing surface as a point cloud, for
//! use as an external keepout in partner optimizers (DESC co-optimization).
//!
//! The cloud samples the faces of the exact audit meshes
//! ([`hbt_clearance_core::geom::u_channel_from_params_framed`] — the same
//! swept solids `pair_audit_batch` collides against), at a caller-chosen
//! surface spacing, so a nearest-point query against the cloud under-estimates
//! the true surface distance by at most ~spacing/√2. Output is one `x y z`
//! row per point, metres, machine Z-up frame, `#`-comment header.
//!
//! ## CLI
//!   emit_cage_cloud <cage.boozer.json> <out.xyz>
//!       [--spacing-mm S]      target surface sample spacing (default 4.0)
//!       [--bracket-w-mm W]    override the casing binormal width (ENG-1
//!                             slimming scenarios; default = artifact params)
//!
//! Exit code 0 on success; load/parse errors exit nonzero on stderr.

use hbt_clearance_core::geom::u_channel_from_params_framed;
use hbt_clearance_core::{decode_boozer_surface_json, Mesh};
use std::io::Write as _;

fn main() {
    if let Err(error) = run() {
        eprintln!("emit_cage_cloud: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut spacing_mm = 4.0_f64;
    let mut bracket_w_mm: Option<f64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--spacing-mm" => {
                i += 1;
                spacing_mm = args
                    .get(i)
                    .ok_or("--spacing-mm requires a value")?
                    .parse()
                    .map_err(|e| format!("parse --spacing-mm: {e}"))?;
            }
            "--bracket-w-mm" => {
                i += 1;
                bracket_w_mm = Some(
                    args.get(i)
                        .ok_or("--bracket-w-mm requires a value")?
                        .parse()
                        .map_err(|e| format!("parse --bracket-w-mm: {e}"))?,
                );
            }
            a if a.starts_with("--") => return Err(format!("unknown flag: {a}")),
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }
    if positional.len() != 2 {
        return Err("usage: emit_cage_cloud <cage.boozer.json> <out.xyz> \
                    [--spacing-mm S] [--bracket-w-mm W]"
            .into());
    }
    if !(0.5..=50.0).contains(&spacing_mm) {
        return Err(format!("--spacing-mm {spacing_mm} outside [0.5, 50]"));
    }

    let text = std::fs::read_to_string(&positional[0])
        .map_err(|e| format!("read '{}': {e}", positional[0]))?;
    let name = std::path::Path::new(&positional[0])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cage.json");
    let artifact =
        decode_boozer_surface_json(&text, name).map_err(|e| format!("decode '{name}': {e}"))?;
    let mut params = artifact.to_params();
    if let Some(w) = bracket_w_mm {
        if !(5.0..=params.bracket_w_mm).contains(&w) {
            return Err(format!(
                "--bracket-w-mm {w} outside [5, {}] (cannot widen beyond the artifact)",
                params.bracket_w_mm
            ));
        }
        params.bracket_w_mm = w;
    }

    let spacing_m = spacing_mm / 1000.0;
    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut coil_count = 0usize;
    for coil in artifact.to_coil_set().iter() {
        let mesh = u_channel_from_params_framed(coil, &params);
        sample_mesh_surface(&mesh, spacing_m, &mut points);
        coil_count += 1;
    }

    let file = std::fs::File::create(&positional[1])
        .map_err(|e| format!("create '{}': {e}", positional[1]))?;
    let mut w = std::io::BufWriter::new(file);
    writeln!(
        w,
        "# banana cage casing surface cloud — {coil_count} coils from {name}\n\
         # generator: u_channel_from_params_framed (identical to the pair_audit_batch solids)\n\
         # bracket {:.4} x {:.4} mm, sample spacing {:.2} mm, {} points, metres, Z-up",
        params.bracket_w_mm,
        params.bracket_d_mm,
        spacing_mm,
        points.len()
    )
    .map_err(|e| e.to_string())?;
    for p in &points {
        writeln!(w, "{:.6} {:.6} {:.6}", p[0], p[1], p[2]).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    eprintln!(
        "emit_cage_cloud: {} coils, {} points at {:.2} mm spacing, bracket {:.4}x{:.4} mm -> {}",
        coil_count,
        points.len(),
        spacing_mm,
        params.bracket_w_mm,
        params.bracket_d_mm,
        positional[1]
    );
    Ok(())
}

/// Sample every triangle of `mesh` on a barycentric grid fine enough that
/// neighboring samples are at most `spacing_m` apart, appending to `out`.
/// Vertices are included via the grid corners, so small triangles contribute
/// at least their own vertices.
fn sample_mesh_surface(mesh: &Mesh, spacing_m: f64, out: &mut Vec<[f32; 3]>) {
    for t in 0..mesh.indices.len() / 3 {
        let a = mesh.positions[mesh.indices[t * 3] as usize];
        let b = mesh.positions[mesh.indices[t * 3 + 1] as usize];
        let c = mesh.positions[mesh.indices[t * 3 + 2] as usize];
        let e1 = edge_len(a, b).max(edge_len(a, c));
        let e2 = edge_len(b, c);
        let n = ((e1.max(e2) / spacing_m).ceil() as usize).max(1);
        for i in 0..=n {
            for j in 0..=(n - i) {
                let u = i as f64 / n as f64;
                let v = j as f64 / n as f64;
                let w = 1.0 - u - v;
                out.push([
                    (a[0] as f64 * w + b[0] as f64 * u + c[0] as f64 * v) as f32,
                    (a[1] as f64 * w + b[1] as f64 * u + c[1] as f64 * v) as f32,
                    (a[2] as f64 * w + b[2] as f64 * u + c[2] as f64 * v) as f32,
                ]);
            }
        }
    }
}

fn edge_len(a: [f32; 3], b: [f32; 3]) -> f64 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) as f64).sqrt()
}
