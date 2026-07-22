//! Native decode and tessellation of Simsopt `SurfaceXYZTensorFourier` flux
//! surfaces.

use crate::boozer_decode::BoozerDecodeError;
use crate::geom::wrapped_grid_mesh;
use crate::render_artifact::{
    BoozerRenderArtifact, BoozerRenderSource, FluxSurfaceMesh, ARTIFACT_TYPE, COORDINATE_FRAME,
    SCHEMA_VERSION,
};
use crate::simson_graph::{
    as_bool, as_i64, as_u64, parse_parenthesized_indices, sanitize_non_finite, Graph,
};
use crate::source_hash::sha256_hex_parts;
use crate::{Mesh, Point};
use serde_json::Value;
use std::collections::HashSet;
use std::f64::consts::TAU;

const SURFACE_CLASS: &str = "SurfaceXYZTensorFourier";
const DEFAULT_N_PHI: usize = 128;
const DEFAULT_N_THETA: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceXYZTensorFourier {
    nfp: i64,
    mpol: usize,
    ntor: usize,
    stellsym: bool,
    clamped_dims: [bool; 3],
    coeffs: Vec<[f64; 3]>,
}

impl SurfaceXYZTensorFourier {
    pub fn nfp(&self) -> i64 {
        self.nfp
    }

    pub fn mpol(&self) -> usize {
        self.mpol
    }

    pub fn ntor(&self) -> usize {
        self.ntor
    }

    pub fn stellsym(&self) -> bool {
        self.stellsym
    }

    /// Simsopt `SurfaceXYZTensorFourier.gamma(phi, theta)` for normalized
    /// toroidal/poloidal turns.
    pub fn gamma(&self, phi: f64, theta: f64) -> Point {
        let phi_angle = TAU * phi;
        let theta_angle = TAU * theta;
        let mut xhat = 0.0;
        let mut yhat = 0.0;
        let mut z = 0.0;
        for m in 0..=2 * self.mpol {
            let theta_basis = basis_theta(m, self.mpol, theta_angle);
            for n in 0..=2 * self.ntor {
                let phi_basis = basis_phi(n, self.ntor, self.nfp, phi_angle);
                let base = phi_basis * theta_basis;
                let coeff = self.coeffs[self.index(m, n)];
                let enforcer = bc_enforcer(self.nfp, phi_angle, theta_angle, m, n);
                xhat += coeff[0] * self.dim_basis(0, m, n, base, enforcer);
                yhat += coeff[1] * self.dim_basis(1, m, n, base, enforcer);
                z += coeff[2] * self.dim_basis(2, m, n, base, enforcer);
            }
        }
        [
            xhat * phi_angle.cos() - yhat * phi_angle.sin(),
            xhat * phi_angle.sin() + yhat * phi_angle.cos(),
            z,
        ]
    }

    pub fn tessellate(&self, n_phi: usize, n_theta: usize) -> Mesh {
        wrapped_grid_mesh(n_phi, n_theta, |phi_index, theta_index| {
            self.gamma(
                phi_index as f64 / n_phi as f64,
                theta_index as f64 / n_theta as f64,
            )
        })
    }

    fn from_graph_node(graph: &Graph<'_>, node: &Value) -> Result<Self, BoozerDecodeError> {
        let nfp = as_i64(node, SURFACE_CLASS, "nfp")?;
        let mpol = as_u64(node, SURFACE_CLASS, "mpol")? as usize;
        let ntor = as_u64(node, SURFACE_CLASS, "ntor")? as usize;
        let stellsym = as_bool(node, SURFACE_CLASS, "stellsym")?;
        let clamped_dims = clamped_dims(node)?;
        let mut surface = Self {
            nfp,
            mpol,
            ntor,
            stellsym,
            clamped_dims,
            coeffs: vec![[0.0; 3]; (2 * mpol + 1) * (2 * ntor + 1)],
        };
        for (name, coeff) in graph.dofs_by_name(node, SURFACE_CLASS)? {
            let (dim, m, n) = parse_coeff_name(&name).ok_or_else(|| {
                BoozerDecodeError::InvalidFluxSurface(format!(
                    "malformed {SURFACE_CLASS} dof name '{name}'"
                ))
            })?;
            if m > 2 * mpol || n > 2 * ntor {
                return Err(BoozerDecodeError::InvalidFluxSurface(format!(
                    "{SURFACE_CLASS} dof '{name}' is outside mpol={mpol}, ntor={ntor}"
                )));
            }
            if skip_dim(stellsym, dim, m, n, mpol, ntor) {
                return Err(BoozerDecodeError::InvalidFluxSurface(format!(
                    "{SURFACE_CLASS} dof '{name}' violates stellarator symmetry block rules"
                )));
            }
            let coeff_index = surface.index(m, n);
            surface.coeffs[coeff_index][dim] = coeff;
        }
        Ok(surface)
    }

    fn index(&self, m: usize, n: usize) -> usize {
        m * (2 * self.ntor + 1) + n
    }

    fn dim_basis(&self, dim: usize, m: usize, n: usize, base: f64, enforcer: f64) -> f64 {
        if self.clamped_dims[dim] && m <= self.mpol && n <= self.ntor {
            base * enforcer
        } else {
            base
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FluxSurface {
    pub id: String,
    pub display_name: String,
    pub volume_label: Option<f64>,
    pub surface: SurfaceXYZTensorFourier,
}

impl FluxSurface {
    pub fn mesh(&self) -> FluxSurfaceMesh {
        let mesh = self.surface.tessellate(DEFAULT_N_PHI, DEFAULT_N_THETA);
        FluxSurfaceMesh {
            id: self.id.clone(),
            volume_label: self.volume_label,
            positions: mesh.positions,
            indices: mesh.indices,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FluxSurfaceInput<'a> {
    pub text: &'a str,
    pub display_name: &'a str,
}

pub fn decode_flux_surface_json(
    text: &str,
    display_name: &str,
) -> Result<FluxSurface, BoozerDecodeError> {
    let root = parse_root(text)?;
    let graph = Graph::new(&root)?;
    let mut surfaces = decode_flux_surfaces_from_graph(&graph, display_name)?;
    if surfaces.is_empty() {
        return Err(BoozerDecodeError::NoFluxSurface);
    }
    Ok(surfaces.remove(0))
}

pub fn decode_flux_surface_render_artifact(
    text: &str,
    display_name: &str,
) -> Result<BoozerRenderArtifact, BoozerDecodeError> {
    decode_flux_surface_set_render_artifact(&[FluxSurfaceInput { text, display_name }])
}

pub fn decode_flux_surface_set_render_artifact(
    inputs: &[FluxSurfaceInput<'_>],
) -> Result<BoozerRenderArtifact, BoozerDecodeError> {
    let mut surfaces = Vec::new();
    for input in inputs {
        let root = parse_root(input.text)?;
        let graph = Graph::new(&root)?;
        surfaces.extend(decode_flux_surfaces_from_graph(&graph, input.display_name)?);
    }
    order_flux_surfaces(&mut surfaces);
    for (index, surface) in surfaces.iter_mut().enumerate() {
        surface.id = format!("flux_surface_{:03}", index + 1);
    }
    if surfaces.is_empty() {
        return Err(BoozerDecodeError::NoFluxSurface);
    }
    Ok(flux_surfaces_to_artifact(
        surfaces,
        inputs
            .iter()
            .map(|input| input.display_name)
            .collect::<Vec<_>>()
            .join(", "),
        sha256_hex_parts(
            inputs
                .iter()
                .flat_map(|input| [input.display_name, input.text]),
        ),
    ))
}

pub(crate) fn decode_flux_surfaces_from_graph(
    graph: &Graph<'_>,
    display_name: &str,
) -> Result<Vec<FluxSurface>, BoozerDecodeError> {
    let mut surfaces = surface_nodes_from_boozer(graph)?;
    if surfaces.is_empty() {
        surfaces = graph
            .nodes_by_class(SURFACE_CLASS)
            .into_iter()
            .map(|node| SurfaceNode {
                node,
                volume_label: None,
            })
            .collect();
    }
    if surfaces.is_empty() {
        return Ok(Vec::new());
    }
    order_surface_nodes(&mut surfaces);
    surfaces
        .into_iter()
        .enumerate()
        .map(|(index, surface_node)| {
            Ok(FluxSurface {
                id: format!("flux_surface_{:03}", index + 1),
                display_name: display_name.to_string(),
                volume_label: surface_node.volume_label,
                surface: SurfaceXYZTensorFourier::from_graph_node(graph, surface_node.node)?,
            })
        })
        .collect()
}

fn parse_root(text: &str) -> Result<Value, BoozerDecodeError> {
    let sanitized = sanitize_non_finite(text);
    serde_json::from_str(&sanitized).map_err(BoozerDecodeError::Json)
}

fn flux_surfaces_to_artifact(
    surfaces: Vec<FluxSurface>,
    display_name: String,
    source_sha256: String,
) -> BoozerRenderArtifact {
    BoozerRenderArtifact {
        artifact_type: ARTIFACT_TYPE.to_string(),
        schema_version: SCHEMA_VERSION,
        source: BoozerRenderSource {
            display_name,
            source_sha256,
            contract_family: "simsopt_surrogate_vacuum".to_string(),
            source_object_class: SURFACE_CLASS.to_string(),
            conversion_mode: "flux_surface_only".to_string(),
            mounting_layout: None,
            retention_worst: None,
            forces: None,
            source_commit: None,
            source_repo: None,
            vacuum_lineage_ok: false,
            finite_current_lineage_ok: false,
            promotion_eligible: false,
        },
        units: "m".to_string(),
        coordinate_frame: COORDINATE_FRAME.to_string(),
        winding_surface: None,
        hardware_contract: None,
        tf_current_ka: None,
        coils: Vec::new(),
        generated_meshes: Vec::new(),
        flux_surfaces: surfaces.into_iter().map(|surface| surface.mesh()).collect(),
        validation: None,
    }
}

#[derive(Clone, Copy)]
struct SurfaceNode<'a> {
    node: &'a Value,
    volume_label: Option<f64>,
}

fn surface_nodes_from_boozer<'a>(
    graph: &Graph<'a>,
) -> Result<Vec<SurfaceNode<'a>>, BoozerDecodeError> {
    let mut surfaces = Vec::new();
    let mut seen: HashSet<*const Value> = HashSet::new();
    for class in ["BoozerSurfaceFiniteI", "BoozerSurface"] {
        for node in graph.nodes_by_class(class) {
            let surface = graph.deref(graph.field(node, class, "surface")?)?;
            let surface_class = surface
                .get("@class")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    BoozerDecodeError::InvalidFluxSurface(
                        "BoozerSurface.surface has no @class".to_string(),
                    )
                })?;
            if surface_class != SURFACE_CLASS {
                return Err(BoozerDecodeError::UnsupportedSurfaceClass(
                    surface_class.to_string(),
                ));
            }
            if seen.insert(surface as *const Value) {
                surfaces.push(SurfaceNode {
                    node: surface,
                    volume_label: node.get("targetlabel").and_then(Value::as_f64),
                });
            }
        }
    }
    Ok(surfaces)
}

fn order_surface_nodes(surfaces: &mut [SurfaceNode<'_>]) {
    if surfaces
        .iter()
        .all(|surface| surface.volume_label.is_some())
    {
        surfaces.sort_by(|a, b| {
            a.volume_label
                .expect("checked all labels")
                .total_cmp(&b.volume_label.expect("checked all labels"))
        });
    }
}

fn order_flux_surfaces(surfaces: &mut [FluxSurface]) {
    if surfaces
        .iter()
        .all(|surface| surface.volume_label.is_some())
    {
        surfaces.sort_by(|a, b| {
            a.volume_label
                .expect("checked all labels")
                .total_cmp(&b.volume_label.expect("checked all labels"))
        });
    }
}

fn clamped_dims(node: &Value) -> Result<[bool; 3], BoozerDecodeError> {
    let dims = node
        .get("clamped_dims")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            BoozerDecodeError::InvalidFluxSurface(
                "SurfaceXYZTensorFourier.clamped_dims is missing".to_string(),
            )
        })?;
    if dims.len() != 3 {
        return Err(BoozerDecodeError::InvalidFluxSurface(
            "SurfaceXYZTensorFourier.clamped_dims must have three entries".to_string(),
        ));
    }
    let mut out = [false; 3];
    for (slot, value) in out.iter_mut().zip(dims) {
        *slot = value.as_bool().ok_or_else(|| {
            BoozerDecodeError::InvalidFluxSurface(
                "SurfaceXYZTensorFourier.clamped_dims entries must be booleans".to_string(),
            )
        })?;
    }
    Ok(out)
}

fn parse_coeff_name(name: &str) -> Option<(usize, usize, usize)> {
    let dim = match name.as_bytes().first()? {
        b'x' => 0,
        b'y' => 1,
        b'z' => 2,
        _ => return None,
    };
    let (m, n) = parse_parenthesized_indices(name)?;
    let m = usize::try_from(m).ok()?;
    let n = usize::try_from(n).ok()?;
    Some((dim, m, n))
}

fn skip_dim(stellsym: bool, dim: usize, m: usize, n: usize, mpol: usize, ntor: usize) -> bool {
    if !stellsym {
        return false;
    }
    match dim {
        0 => (n <= ntor && m > mpol) || (n > ntor && m <= mpol),
        1 | 2 => (n <= ntor && m <= mpol) || (n > ntor && m > mpol),
        _ => false,
    }
}

fn basis_phi(n: usize, ntor: usize, nfp: i64, phi: f64) -> f64 {
    if n <= ntor {
        (nfp as f64 * n as f64 * phi).cos()
    } else {
        (nfp as f64 * (n - ntor) as f64 * phi).sin()
    }
}

fn basis_theta(m: usize, mpol: usize, theta: f64) -> f64 {
    if m <= mpol {
        (m as f64 * theta).cos()
    } else {
        ((m - mpol) as f64 * theta).sin()
    }
}

fn bc_enforcer(nfp: i64, phi: f64, theta: f64, m: usize, n: usize) -> f64 {
    let _ = (m, n);
    (nfp as f64 * phi / 2.0).sin().powi(2) + (theta / 2.0).sin().powi(2)
}
