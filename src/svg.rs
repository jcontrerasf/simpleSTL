//! Dibujos SVG extruidos: los rellenos y trazos del archivo como una región plana.
//!
//! usvg lee el archivo y lo simplifica: resuelve estilos, `<use>`, transformaciones y
//! unidades, convierte rectángulos, círculos, etc. en trazados y el texto en curvas (con
//! las fuentes del sistema). Cada relleno aporta su región según su regla (`nonzero` o
//! `evenodd`) y cada trazo, el contorno de la línea con su grosor, uniones y extremos.
//! Todo se une en una sola región: los colores no cuentan, así que una figura blanca
//! sobre otra negra no la agujerea. Se ignoran imágenes, degradados y máscaras.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use usvg::tiny_skia_path::{self, PathSegment, Transform};
use usvg::{Group, Node};

use crate::csg;
use crate::i18n::tr;
use crate::mesh::MeshData;
use crate::outline::{Flattener, TOLERANCE};
use ttf_parser::OutlineBuilder;

/// mm por unidad de usuario del SVG (px CSS: 96 por pulgada).
const MM_PER_PX: f32 = 25.4 / 96.0;

/// Silueta de un SVG en mm, con Y hacia arriba, ya unida en una región.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    /// Nombre del archivo, sin la extensión.
    pub name: String,
    pub polygons: Vec<Vec<[f64; 2]>>,
    /// Ancho y alto naturales (según las unidades del archivo).
    pub size: [f64; 2],
}

impl std::fmt::Debug for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shape({:?}, {} contornos, {:.2}×{:.2} mm)", self.name, self.polygons.len(), self.size[0], self.size[1])
    }
}

impl Shape {
    /// Sólido de la silueta escalada a `width` de ancho y extruida `depth` en Z, centrado
    /// en el origen.
    pub fn mesh(&self, width: f32, depth: f32) -> Option<MeshData> {
        let k = width as f64 / self.size[0];
        let polygons: Vec<Vec<[f64; 2]>> = self.polygons.iter().map(|p| p.iter().map(|q| [q[0] * k, q[1] * k]).collect()).collect();
        csg::extrude_polygons(&polygons, depth)
    }

    /// Ancho inicial: el natural si es razonable para imprimir; si no (un ícono de 24 px
    /// mide 6 mm), 50 mm.
    pub fn default_width(&self) -> f32 {
        let longest = self.size[0].max(self.size[1]);
        let width = if (10.0..=300.0).contains(&longest) { self.size[0] } else { self.size[0] * 50.0 / longest };
        (width as f32).max(crate::primitives::MIN_SIZE)
    }
}

pub fn load_file(path: &Path) -> Result<Arc<Shape>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let name = path.file_stem().map_or_else(|| "SVG".into(), |n| n.to_string_lossy().into_owned());
    parse(&data, name, path.parent()).map(Arc::new)
}

fn parse(data: &[u8], name: String, dir: Option<&Path>) -> Result<Shape, String> {
    let options = usvg::Options { resources_dir: dir.map(Path::to_path_buf), fontdb: crate::text::database(), ..Default::default() };
    let tree = usvg::Tree::from_data(data, &options).map_err(|e| e.to_string())?;
    let mut regions = Vec::new();
    // De px a mm, dando vuelta la Y (en SVG crece hacia abajo).
    collect(tree.root(), Transform::from_scale(MM_PER_PX, -MM_PER_PX), &mut regions);
    let polygons = csg::union_regions(&regions);
    let points = || polygons.iter().flatten();
    let min = [0, 1].map(|i| points().map(|p| p[i]).fold(f64::INFINITY, f64::min));
    let max = [0, 1].map(|i| points().map(|p| p[i]).fold(f64::NEG_INFINITY, f64::max));
    let size = [max[0] - min[0], max[1] - min[1]];
    if polygons.is_empty() || size[0] <= 0.0 || size[1] <= 0.0 {
        return Err(tr("el SVG no tiene figuras rellenas ni trazos", "the SVG has no filled shapes or strokes").into());
    }
    Ok(Shape { name, polygons, size })
}

/// Agrega las regiones de los trazados de `group` (en mm, con `to_mm` aplicada después de
/// sus transformaciones).
fn collect(group: &Group, to_mm: Transform, regions: &mut Vec<(Vec<Vec<[f64; 2]>>, bool)>) {
    for node in group.children() {
        match node {
            Node::Group(group) => collect(group, to_mm, regions),
            Node::Text(text) => collect(text.flattened(), to_mm, regions),
            Node::Path(path) if path.is_visible() => {
                let transform = path.abs_transform().post_concat(to_mm);
                if let Some(fill) = path.fill()
                    && let Some(polygons) = flatten(path.data().clone(), transform)
                {
                    regions.push((polygons, fill.rule() == usvg::FillRule::EvenOdd));
                }
                if let Some(stroke) = path.stroke() {
                    // El trazo se calcula antes de transformar: una escala despareja lo deforma.
                    let (sx, sy) = transform.get_scale();
                    let precision = sx.max(sy) / TOLERANCE as f32;
                    if let Some(outline) = path.data().stroke(&stroke.to_tiny_skia(), precision.max(1.0))
                        && let Some(polygons) = flatten(outline, transform)
                    {
                        regions.push((polygons, false));
                    }
                }
            }
            Node::Path(_) | Node::Image(_) => {}
        }
    }
}

/// Polígonos de un trazado ya transformado a mm; `None` si no encierra nada.
fn flatten(path: tiny_skia_path::Path, transform: Transform) -> Option<Vec<Vec<[f64; 2]>>> {
    let path = path.transform(transform)?;
    let mut flattener = Flattener::new(1.0);
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => flattener.move_to(p.x, p.y),
            PathSegment::LineTo(p) => flattener.line_to(p.x, p.y),
            PathSegment::QuadTo(p1, p) => flattener.quad_to(p1.x, p1.y, p.x, p.y),
            PathSegment::CubicTo(p1, p2, p) => flattener.curve_to(p1.x, p1.y, p2.x, p2.y, p.x, p.y),
            PathSegment::Close => flattener.close(),
        }
    }
    // Un relleno abierto se cierra solo, como en SVG.
    flattener.finish();
    (!flattener.polygons.is_empty()).then_some(flattener.polygons)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(svg: &str) -> Result<Shape, String> {
        parse(svg.as_bytes(), "prueba".into(), None)
    }

    fn area(shape: &Shape) -> f64 {
        // Fórmula del área de Gauss; los agujeros giran al revés y restan.
        shape
            .polygons
            .iter()
            .map(|p| (0..p.len()).map(|i| p[i][0] * p[(i + 1) % p.len()][1] - p[(i + 1) % p.len()][0] * p[i][1]).sum::<f64>() / 2.0)
            .sum()
    }

    #[test]
    fn units_become_millimetres() {
        let s = shape(r#"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="20mm" viewBox="0 0 4 2"><rect width="4" height="2"/></svg>"#).unwrap();
        assert!((s.size[0] - 40.0).abs() < 1e-3 && (s.size[1] - 20.0).abs() < 1e-3, "{s:?}");
        assert!((area(&s) - 800.0).abs() < 1e-2);
        let mesh = s.mesh(20.0, 3.0).unwrap();
        assert!(mesh.topology().is_closed());
        assert!((mesh.volume().abs() - 10.0 * 20.0 * 3.0).abs() < 1e-2);
    }

    #[test]
    fn fill_rules_and_holes() {
        // Dos cuadrados concéntricos girando igual: con evenodd el interior es un agujero;
        // con nonzero no.
        let d = "M0 0H30V30H0Z M10 10H20V20H10Z";
        let svg = |rule| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="30mm" viewBox="0 0 30 30"><path fill-rule="{rule}" d="{d}"/></svg>"#);
        assert!((area(&shape(&svg("evenodd")).unwrap()) - 800.0).abs() < 1e-2);
        assert!((area(&shape(&svg("nonzero")).unwrap()) - 900.0).abs() < 1e-2);
    }

    #[test]
    fn strokes_have_their_width_and_overlaps_merge() {
        // Línea de 20 de largo y 2 de grosor (extremos planos) cruzada por un cuadrado.
        let s = shape(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="30mm" viewBox="0 0 30 30">
                <line x1="5" y1="15" x2="25" y2="15" stroke="black" stroke-width="2"/>
                <rect x="10" y="10" width="10" height="10" fill="red"/>
            </svg>"#,
        )
        .unwrap();
        // 40 de la línea + 100 del cuadrado − 20 que se superponen.
        assert!((area(&s) - 120.0).abs() < 1e-2, "{}", area(&s));
        assert!(s.mesh(30.0, 1.0).is_some_and(|m| m.topology().is_closed()));
    }

    #[test]
    fn transforms_and_y_axis() {
        // Un triángulo con la punta hacia abajo en el SVG queda con la punta hacia abajo.
        let s = shape(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20mm" height="20mm" viewBox="0 0 20 20">
                <g transform="translate(10 0) scale(2)"><path d="M-5 0H5L0 10Z"/></g>
            </svg>"#,
        )
        .unwrap();
        assert!((s.size[0] - 20.0).abs() < 1e-3 && (s.size[1] - 20.0).abs() < 1e-3, "{s:?}");
        let tip = s.polygons.iter().flatten().min_by(|a, b| a[1].total_cmp(&b[1])).unwrap();
        assert!((tip[0] - 10.0).abs() < 1e-3, "punta {tip:?}");
    }

    #[test]
    fn real_file_loads() {
        let s = load_file(Path::new("packaging/simplestl.svg")).unwrap();
        assert_eq!(s.name, "simplestl");
        assert!(s.mesh(s.default_width(), 2.0).is_some_and(|m| m.topology().is_closed()));
    }

    #[test]
    fn empty_or_invalid_files_fail() {
        assert!(shape(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="none"/></svg>"#).is_err());
        assert!(shape("no es un svg").is_err());
    }
}
