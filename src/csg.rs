//! Booleanas y cortes por plano, delegados a Manifold.
//!
//! Manifold exige mallas cerradas y orientables; `MeshData::topology` permite
//! avisarle al usuario antes de intentar la operación.

use manifold3d::{CrossSection, FillRule, Manifold, OpType};

use crate::i18n::tr;
use crate::mesh::MeshData;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Difference,
    Intersection,
}

impl BooleanOp {
    pub fn label(self) -> &'static str {
        match self {
            BooleanOp::Union => tr("Unión", "Union"),
            BooleanOp::Difference => tr("Resta", "Difference"),
            BooleanOp::Intersection => tr("Intersección", "Intersection"),
        }
    }

    /// Operador para nombrar el resultado. La fuente de egui no trae ∪ ni ∩.
    pub fn symbol(self) -> &'static str {
        match self {
            BooleanOp::Union => "+",
            BooleanOp::Difference => "−",
            BooleanOp::Intersection => "&",
        }
    }
}

fn to_manifold(mesh: &MeshData) -> Result<Manifold, String> {
    let vertices: Vec<f64> = mesh.vertices.iter().flatten().map(|&c| c as f64).collect();
    let triangles: Vec<u64> = mesh.triangles.iter().flatten().map(|&i| i as u64).collect();
    Manifold::from_mesh_f64(&vertices, 3, &triangles)
        .map_err(|e| format!("{}: {e}", tr("Manifold rechazó la malla (¿no es cerrada?)", "Manifold rejected the mesh (is it not closed?)")))
}

fn from_manifold(manifold: &Manifold) -> Option<MeshData> {
    if manifold.is_empty() {
        return None;
    }
    let (props, n_props, triangles) = manifold.to_mesh_f64();
    let vertices = props
        .chunks_exact(n_props)
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    let triangles = triangles
        .chunks_exact(3)
        .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32])
        .collect();
    Some(MeshData { vertices, triangles })
}

/// Booleana de varias mallas de una pasada: unión o intersección de todas, o la primera
/// menos todas las demás. Devuelve `Ok(None)` si el resultado es vacío (p. ej.
/// intersección de objetos disjuntos).
pub fn boolean_many(meshes: &[MeshData], op: BooleanOp) -> Result<Option<MeshData>, String> {
    let op = match op {
        BooleanOp::Union => OpType::Add,
        BooleanOp::Difference => OpType::Subtract,
        BooleanOp::Intersection => OpType::Intersect,
    };
    let manifolds = meshes.iter().map(to_manifold).collect::<Result<Vec<_>, _>>()?;
    let result = Manifold::batch_boolean(&manifolds, op);
    result.status().map_err(|e| format!("{}: {e}", tr("falló la operación", "the operation failed")))?;
    Ok(from_manifold(&result))
}

/// Fusiona en un solo sólido las piezas sueltas de una malla cerrada (p. ej. un STL
/// exportado como grupo de cuerpos que se tocan o se superponen). Devuelve la malla
/// fusionada y cuántas piezas tenía, o `Ok(None)` si ya era una sola pieza.
///
/// Cada pieza por separado es un sólido válido aunque juntas se intersequen, así que se
/// unen pieza a pieza; unir la malla completa consigo misma daría un resultado erróneo.
pub fn merge_parts(mesh: &MeshData) -> Result<Option<(MeshData, usize)>, String> {
    let parts = to_manifold(mesh)?.decompose();
    if parts.len() < 2 {
        return Ok(None);
    }
    let merged = Manifold::batch_union(&parts);
    merged.status().map_err(|e| format!("{}: {e}", tr("falló la operación", "the operation failed")))?;
    Ok(from_manifold(&merged).map(|m| (m, parts.len())))
}

/// Corta por el plano `normal · p = offset` y cierra ambas caras del corte.
/// Devuelve (lado positivo, lado negativo); un lado es `None` si queda vacío.
pub fn split(mesh: &MeshData, normal: [f64; 3], offset: f64) -> Result<(Option<MeshData>, Option<MeshData>), String> {
    let (positive, negative) = to_manifold(mesh)?.split_by_plane(normal, offset);
    Ok((from_manifold(&positive), from_manifold(&negative)))
}

/// Paralelepípedo centrado en el origen.
pub fn cube(x: f32, y: f32, z: f32) -> Option<MeshData> {
    from_manifold(&Manifold::cube(x as f64, y as f64, z as f64, true))
}

/// Esfera centrada en el origen.
pub fn sphere(radius: f32, segments: u32) -> Option<MeshData> {
    from_manifold(&Manifold::sphere(radius as f64, segments as i32))
}

/// Tronco de cono a lo largo de Z, centrado en el origen. Con radios iguales es un
/// cilindro; con `radius_top = 0`, un cono con punta.
pub fn cylinder(radius_bottom: f32, radius_top: f32, height: f32, segments: u32) -> Option<MeshData> {
    from_manifold(&Manifold::cylinder(height as f64, radius_bottom as f64, radius_top as f64, segments as i32, true))
}

/// Tubo a lo largo de Z, centrado en el origen: cilindro con un agujero pasante.
/// `radius_inner` debe ser menor que `radius_outer`.
pub fn tube(radius_outer: f32, radius_inner: f32, height: f32, segments: u32) -> Option<MeshData> {
    let (h, n) = (height as f64, segments as i32);
    let outer = Manifold::cylinder(h, radius_outer as f64, radius_outer as f64, n, true);
    // Más alto que el exterior, para que no queden tapas coplanares de espesor nulo.
    let hole = Manifold::cylinder(h * 2.0, radius_inner as f64, radius_inner as f64, n, true);
    from_manifold(&outer.boolean(&hole, OpType::Subtract))
}

/// Paralelepípedo centrado en el origen con las aristas verticales redondeadas con
/// `radius`. Con `radius` igual a la mitad del lado menor, la base es una ranura (dos
/// semicírculos unidos por rectas). `segments` es por vuelta completa.
pub fn rounded_box(x: f32, y: f32, z: f32, radius: f32, segments: u32) -> Option<MeshData> {
    if radius <= 0.0 {
        return cube(x, y, z);
    }
    // Es convexo: basta la envolvente de los arcos de las cuatro esquinas, arriba y abajo.
    let (cx, cy) = (x / 2.0 - radius, y / 2.0 - radius);
    let steps = (segments / 4).max(1);
    let mut points = Vec::new();
    for (quarter, (sx, sy)) in [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)].into_iter().enumerate() {
        for k in 0..=steps {
            let angle = std::f32::consts::FRAC_PI_2 * (quarter as f32 + k as f32 / steps as f32);
            let (px, py) = (sx * cx + radius * angle.cos(), sy * cy + radius * angle.sin());
            points.push([px, py, -z / 2.0]);
            points.push([px, py, z / 2.0]);
        }
    }
    convex_hull(&points)
}

/// Extruye en Z, con altura `depth`, la región que encierran los contornos `polygons`
/// según la regla "distinto de cero" (la de las fuentes TrueType: los agujeros giran al
/// revés). El sólido queda centrado en el origen.
pub fn extrude_polygons(polygons: &[Vec<[f64; 2]>], depth: f32) -> Option<MeshData> {
    let section = CrossSection::from_polygons_with_fill_rule(polygons, FillRule::NonZero);
    if section.is_empty() {
        return None;
    }
    let solid = section.extrude(depth as f64);
    let bbox = solid.bounding_box()?;
    let (min, max) = (bbox.min(), bbox.max());
    let center = [0, 1, 2].map(|i| (min[i] + max[i]) / 2.0);
    from_manifold(&solid.translate(-center[0], -center[1], -center[2]))
}

/// Unión de varias regiones planas, cada una con sus contornos y su regla de relleno
/// (`even_odd`: par-impar; si no, distinto de cero). Devuelve contornos que encierran lo
/// mismo con la regla "distinto de cero", listos para `extrude_polygons`.
pub fn union_regions(regions: &[(Vec<Vec<[f64; 2]>>, bool)]) -> Vec<Vec<[f64; 2]>> {
    let sections: Vec<CrossSection> = regions
        .iter()
        .map(|(polygons, even_odd)| {
            let rule = if *even_odd { FillRule::EvenOdd } else { FillRule::NonZero };
            CrossSection::from_polygons_with_fill_rule(polygons, rule)
        })
        .collect();
    CrossSection::batch_union(&sections).to_polygons()
}

/// Envolvente convexa de un conjunto de puntos.
pub fn convex_hull(points: &[[f32; 3]]) -> Option<MeshData> {
    let points: Vec<[f64; 3]> = points.iter().map(|p| p.map(|c| c as f64)).collect();
    from_manifold(&Manifold::hull_pts(&points))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn cube() -> MeshData {
        MeshData::load_stl(Path::new("samples/cubo.stl")).unwrap()
    }

    fn sphere() -> MeshData {
        MeshData::load_stl(Path::new("samples/esfera.stl")).unwrap()
    }

    #[test]
    fn boolean_volumes_are_consistent() {
        let (a, b) = (cube(), sphere());
        let volume = |op| boolean_many(&[a.clone(), b.clone()], op).unwrap().unwrap().volume().abs();
        let (union, difference, intersection) =
            (volume(BooleanOp::Union), volume(BooleanOp::Difference), volume(BooleanOp::Intersection));

        // A = (A − B) + (A ∩ B)  y  A ∪ B = A + B − (A ∩ B)
        let (va, vb) = (a.volume().abs(), b.volume().abs());
        assert!((difference + intersection - va).abs() < 1.0);
        assert!((union - (va + vb - intersection)).abs() < 1.0);
        assert!(intersection > 0.0 && intersection < vb);
    }

    /// Cubo de lado 10 con la esquina mínima en (x, 0, 0).
    fn cube_at(x: f32) -> MeshData {
        let mut mesh = super::cube(10.0, 10.0, 10.0).unwrap();
        for v in &mut mesh.vertices {
            v[0] += x + 5.0;
            v[1] += 5.0;
            v[2] += 5.0;
        }
        mesh
    }

    #[test]
    fn many_objects_in_one_pass() {
        // Tres cubos en fila, corridos 3 en X: x de 0 a 10, de 3 a 13 y de 6 a 16.
        let cubes = [cube_at(0.0), cube_at(3.0), cube_at(6.0)];
        let volume = |meshes: &[MeshData], op| boolean_many(meshes, op).unwrap().map(|m| m.volume().abs());
        // Unión: de x = 0 a 16.
        assert!((volume(&cubes, BooleanOp::Union).unwrap() - 1600.0).abs() < 1e-2);
        // El primero menos los otros dos: de x = 0 a 3.
        assert!((volume(&cubes, BooleanOp::Difference).unwrap() - 300.0).abs() < 1e-2);
        // Intersección de los tres: de x = 6 a 10.
        assert!((volume(&cubes, BooleanOp::Intersection).unwrap() - 400.0).abs() < 1e-2);
        // Disjuntos: vacío.
        assert_eq!(volume(&[cube_at(0.0), cube_at(20.0)], BooleanOp::Intersection), None);
    }

    #[test]
    fn split_cube_in_half() {
        let (top, bottom) = split(&cube(), [0.0, 0.0, 1.0], 5.0).unwrap();
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert!(top.topology().is_closed() && bottom.topology().is_closed());
        assert!((top.volume().abs() - 20.0 * 20.0 * 15.0).abs() < 1e-2);
        assert!((bottom.volume().abs() - 20.0 * 20.0 * 5.0).abs() < 1e-2);
    }

    #[test]
    fn hull_of_cube_is_the_cube() {
        let hull = convex_hull(&cube().vertices).unwrap();
        assert!(hull.topology().is_closed());
        assert!((hull.volume().abs() - 8000.0).abs() < 1e-2);
    }

    #[test]
    fn tilted_cut_preserves_volume() {
        let normal: [f64; 3] = [1.0, 1.0, 2.0];
        let len = normal.iter().map(|c| c * c).sum::<f64>().sqrt();
        let normal = normal.map(|c| c / len);
        // Plano por el centro del cubo (10, 10, 10).
        let offset = 10.0 * (normal[0] + normal[1] + normal[2]);
        let (a, b) = split(&cube(), normal, offset).unwrap();
        let total = a.unwrap().volume().abs() + b.unwrap().volume().abs();
        assert!((total - 8000.0).abs() < 1e-1);
    }

    #[test]
    fn plane_outside_leaves_one_side_empty() {
        let (top, bottom) = split(&cube(), [0.0, 0.0, 1.0], 100.0).unwrap();
        assert!(top.is_none());
        assert!(bottom.is_some());
    }
}
