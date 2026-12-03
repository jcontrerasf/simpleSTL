//! Texto extruido: fuentes del sistema o de un archivo, contornos de los glifos y su sólido.
//!
//! Las fuentes del sistema se buscan con fontdb (fontconfig en Linux, las carpetas de
//! fuentes en Windows y macOS) la primera vez que se necesitan. Los contornos salen de
//! ttf-parser y Manifold los extruye (`csg::extrude_polygons`). No hay "shaping": cada
//! carácter es un glifo, con el kerning de la tabla `kern` si la fuente la trae; alcanza
//! para el latín, el griego y el cirílico, pero no para escrituras como el árabe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use ttf_parser::{Face, GlyphId, OutlineBuilder};

use crate::csg;
use crate::i18n::tr;
use crate::mesh::MeshData;

/// Una cara de una fuente: familia y estilo para mostrar, y dónde están sus datos.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub family: String,
    pub style: String,
    /// `None`: una de las fuentes Inter que trae el programa (por si el sistema no tiene).
    pub path: Option<PathBuf>,
    /// Índice de la cara dentro del archivo (una colección .ttc trae varias); en las
    /// incluidas, 0 es Regular y 1 SemiBold.
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Una familia con sus estilos (Regular, Bold, Italic…), lista para el selector.
pub struct Family {
    pub name: String,
    pub faces: Vec<FontSpec>,
}

const BUNDLED: [(&str, &[u8]); 2] = [
    ("Regular", include_bytes!("../assets/fonts/Inter-Regular.ttf")),
    ("SemiBold", include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
];
const BUNDLED_FAMILY: &str = "Inter";

/// Familias que se prueban, en orden, para el texto nuevo.
const PREFERRED: [&str; 7] = ["DejaVu Sans", "Noto Sans", "Liberation Sans", "Arial", "Segoe UI", "Helvetica", "Cantarell"];

/// Tolerancia al aplanar las curvas de los glifos, en mm.
const TOLERANCE: f64 = 0.01;

struct Fonts {
    db: fontdb::Database,
    /// Lista para el selector; se rehace al cargar un archivo.
    families: Option<Arc<Vec<Family>>>,
    /// Datos de cada archivo ya leído, para no releerlo en cada regeneración.
    data: HashMap<PathBuf, Arc<Vec<u8>>>,
}

fn fonts() -> MutexGuard<'static, Fonts> {
    static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            Mutex::new(Fonts { db, families: None, data: HashMap::new() })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn style_name(face: &fontdb::FaceInfo) -> String {
    let weight = match face.weight.0 {
        0..=149 => "Thin",
        150..=249 => "ExtraLight",
        250..=349 => "Light",
        350..=449 => "Regular",
        450..=549 => "Medium",
        550..=649 => "SemiBold",
        650..=749 => "Bold",
        750..=849 => "ExtraBold",
        _ => "Black",
    };
    let stretch = match face.stretch {
        fontdb::Stretch::Normal => "",
        fontdb::Stretch::UltraCondensed | fontdb::Stretch::ExtraCondensed => "ExtraCondensed ",
        fontdb::Stretch::Condensed | fontdb::Stretch::SemiCondensed => "Condensed ",
        _ => "Expanded ",
    };
    let slant = match face.style {
        fontdb::Style::Normal => "",
        fontdb::Style::Italic => " Italic",
        fontdb::Style::Oblique => " Oblique",
    };
    match (weight, slant) {
        ("Regular", "") => format!("{stretch}Regular"),
        ("Regular", _) => format!("{stretch}{}", slant.trim_start()),
        _ => format!("{stretch}{weight}{slant}"),
    }
}

fn spec_of(face: &fontdb::FaceInfo) -> Option<FontSpec> {
    let path = match &face.source {
        fontdb::Source::File(path) => path.clone(),
        _ => return None,
    };
    let family = face.families.first()?.0.clone();
    Some(FontSpec { family, style: style_name(face), path: Some(path), index: face.index })
}

fn bundled(index: usize) -> FontSpec {
    FontSpec { family: BUNDLED_FAMILY.into(), style: BUNDLED[index].0.into(), path: None, index: index as u32 }
}

/// Familias disponibles, ordenadas por nombre. Las Inter incluidas solo aparecen si el
/// sistema no tiene una familia Inter propia.
pub fn families() -> Arc<Vec<Family>> {
    let mut fonts = fonts();
    if let Some(families) = &fonts.families {
        return families.clone();
    }
    let mut by_name: HashMap<String, Vec<FontSpec>> = HashMap::new();
    for spec in fonts.db.faces().filter_map(spec_of) {
        let faces = by_name.entry(spec.family.clone()).or_default();
        if !faces.iter().any(|f| f.style == spec.style) {
            faces.push(spec);
        }
    }
    by_name.entry(BUNDLED_FAMILY.into()).or_insert_with(|| (0..BUNDLED.len()).map(bundled).collect());
    let mut families: Vec<Family> = by_name
        .into_iter()
        .map(|(name, mut faces)| {
            // Regular primero; luego por nombre.
            faces.sort_by_key(|f| (f.style != "Regular", f.style.clone()));
            Family { name, faces }
        })
        .collect();
    families.sort_by_key(|f| f.name.to_lowercase());
    let families = Arc::new(families);
    fonts.families = Some(families.clone());
    families
}

/// Fuente del texto nuevo: una sans común del sistema, o la Inter incluida.
pub fn default_font() -> FontSpec {
    let families = families();
    PREFERRED
        .iter()
        .find_map(|name| families.iter().find(|f| f.name == *name))
        .and_then(|f| f.faces.first().cloned())
        .unwrap_or_else(|| bundled(0))
}

/// Agrega un archivo .ttf/.otf/.ttc a las fuentes disponibles y devuelve sus caras.
pub fn load_file(path: &Path) -> Result<Vec<FontSpec>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
    if Face::parse(&data, 0).is_err() {
        return Err(tr("el archivo no es una fuente TrueType u OpenType", "the file is not a TrueType or OpenType font").into());
    }
    let mut fonts = fonts();
    let before: Vec<fontdb::ID> = fonts.db.faces().map(|f| f.id).collect();
    fonts.db.load_font_file(path).map_err(|e| e.to_string())?;
    let mut specs: Vec<FontSpec> =
        fonts.db.faces().filter(|f| !before.contains(&f.id)).filter_map(spec_of).collect();
    if specs.is_empty() {
        // Ya estaba cargada (p. ej. es una fuente del sistema): se busca por ruta.
        specs = fonts.db.faces().filter(|f| matches!(&f.source, fontdb::Source::File(p) if p == path)).filter_map(spec_of).collect();
    }
    specs.truncate(count as usize);
    fonts.data.insert(path.to_path_buf(), Arc::new(data));
    fonts.families = None;
    if specs.is_empty() {
        return Err(tr("la fuente no tiene un nombre de familia", "the font has no family name").into());
    }
    Ok(specs)
}

/// Datos de una fuente: los de una incluida en el binario o los leídos de un archivo.
enum FontData {
    Bundled(&'static [u8]),
    File(Arc<Vec<u8>>),
}

impl std::ops::Deref for FontData {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            FontData::Bundled(bytes) => bytes,
            FontData::File(data) => data,
        }
    }
}

fn font_data(font: &FontSpec) -> Result<FontData, String> {
    let Some(path) = &font.path else {
        let (_, bytes) = BUNDLED.get(font.index as usize).ok_or("fuente incluida inexistente")?;
        return Ok(FontData::Bundled(bytes));
    };
    let mut fonts = fonts();
    if let Some(data) = fonts.data.get(path) {
        return Ok(FontData::File(data.clone()));
    }
    let data = Arc::new(std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?);
    fonts.data.insert(path.clone(), data.clone());
    Ok(FontData::File(data))
}

/// Aplana el contorno de un glifo en polígonos, ya en mm y en su lugar del texto.
struct Flattener {
    scale: f64,
    origin: [f64; 2],
    current: Vec<[f64; 2]>,
    polygons: Vec<Vec<[f64; 2]>>,
}

impl Flattener {
    fn point(&self, x: f32, y: f32) -> [f64; 2] {
        [self.origin[0] + x as f64 * self.scale, self.origin[1] + y as f64 * self.scale]
    }

    fn last(&self) -> [f64; 2] {
        *self.current.last().unwrap_or(&self.origin)
    }

    /// Segmentos para que la cuerda se aparte de la curva menos que `TOLERANCE`, a partir
    /// de la segunda diferencia de los puntos de control.
    fn steps(deviation: f64) -> usize {
        ((deviation / TOLERANCE).sqrt().ceil() as usize).clamp(1, 64)
    }

    fn finish(&mut self) {
        let mut contour = std::mem::take(&mut self.current);
        if contour.len() > 1 && contour.first() == contour.last() {
            contour.pop();
        }
        if contour.len() >= 3 {
            self.polygons.push(contour);
        }
    }
}

fn dist(a: [f64; 2]) -> f64 {
    a[0].hypot(a[1])
}

impl OutlineBuilder for Flattener {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish();
        let p = self.point(x, y);
        self.current.push(p);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.current.push(p);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (p0, p1, p2) = (self.last(), self.point(x1, y1), self.point(x, y));
        let deviation = dist([p0[0] - 2.0 * p1[0] + p2[0], p0[1] - 2.0 * p1[1] + p2[1]]) / 4.0;
        let n = Self::steps(deviation);
        for k in 1..=n {
            let t = k as f64 / n as f64;
            let u = 1.0 - t;
            let q = [0, 1].map(|i| u * u * p0[i] + 2.0 * u * t * p1[i] + t * t * p2[i]);
            self.current.push(q);
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (p0, p1, p2, p3) = (self.last(), self.point(x1, y1), self.point(x2, y2), self.point(x, y));
        let d1 = dist([p0[0] - 2.0 * p1[0] + p2[0], p0[1] - 2.0 * p1[1] + p2[1]]);
        let d2 = dist([p1[0] - 2.0 * p2[0] + p3[0], p1[1] - 2.0 * p2[1] + p3[1]]);
        let n = Self::steps(0.75 * d1.max(d2));
        for k in 1..=n {
            let t = k as f64 / n as f64;
            let u = 1.0 - t;
            let q = [0, 1].map(|i| u * u * u * p0[i] + 3.0 * u * u * t * p1[i] + 3.0 * u * t * t * p2[i] + t * t * t * p3[i]);
            self.current.push(q);
        }
    }

    fn close(&mut self) {
        self.finish();
    }
}

fn kerning(face: &Face, left: GlyphId, right: GlyphId) -> i16 {
    let Some(kern) = face.tables().kern else { return 0 };
    kern.subtables
        .into_iter()
        .filter(|s| s.horizontal && !s.variable)
        .find_map(|s| s.glyphs_kerning(left, right))
        .unwrap_or(0)
}

/// Contornos del texto en mm, con las mayúsculas de altura `height`. Cada línea (`\n`)
/// se alinea según `align`; la primera tiene su línea base en y = 0.
pub fn outlines(text: &str, font: &FontSpec, height: f32, align: Align) -> Result<Vec<Vec<[f64; 2]>>, String> {
    let data = font_data(font)?;
    let face = Face::parse(&data, font.index).map_err(|e| format!("{}: {e}", font.family))?;
    let notdef = GlyphId(0);
    let glyph = |c: char| face.glyph_index(c).unwrap_or(notdef);
    // Altura de las mayúsculas: la del OS/2, o la de la «H», o el ascendente.
    let cap = face
        .capital_height()
        .filter(|&h| h > 0)
        .or_else(|| face.glyph_bounding_box(glyph('H')).map(|b| b.y_max))
        .filter(|&h| h > 0)
        .unwrap_or(face.ascender().max(1));
    let scale = height as f64 / cap as f64;
    let line_height = (face.ascender() as f64 - face.descender() as f64 + face.line_gap() as f64) * scale;

    let mut flattener = Flattener { scale, origin: [0.0, 0.0], current: Vec::new(), polygons: Vec::new() };
    for (row, line) in text.lines().enumerate() {
        let glyphs: Vec<GlyphId> = line.chars().filter(|c| !c.is_control()).map(glyph).collect();
        let mut pen = Vec::with_capacity(glyphs.len());
        let mut x = 0.0;
        for (k, &g) in glyphs.iter().enumerate() {
            if k > 0 {
                x += kerning(&face, glyphs[k - 1], g) as f64 * scale;
            }
            pen.push(x);
            x += face.glyph_hor_advance(g).unwrap_or(0) as f64 * scale;
        }
        let shift = match align {
            Align::Left => 0.0,
            Align::Center => -x / 2.0,
            Align::Right => -x,
        };
        let y = -(row as f64) * line_height;
        for (&g, &px) in glyphs.iter().zip(&pen) {
            flattener.origin = [px + shift, y];
            face.outline_glyph(g, &mut flattener);
            flattener.finish();
        }
    }
    Ok(flattener.polygons)
}

/// Sólido del texto extruido `depth` en Z, centrado en el origen. `None` si no hay nada
/// que dibujar (texto vacío o solo espacios) o no se pudo leer la fuente.
pub fn mesh(text: &str, font: &FontSpec, height: f32, depth: f32, align: Align) -> Option<MeshData> {
    let polygons = outlines(text, font, height, align).ok()?;
    if polygons.is_empty() {
        return None;
    }
    csg::extrude_polygons(&polygons, depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inter() -> FontSpec {
        bundled(0)
    }

    fn volume(text: &str, depth: f32) -> f32 {
        let mesh = mesh(text, &inter(), 10.0, depth, Align::Left).unwrap();
        assert!(mesh.topology().is_closed(), "{text}");
        mesh.volume().abs()
    }

    #[test]
    fn text_is_a_closed_solid_proportional_to_depth() {
        let v1 = volume("Hola ñandú", 2.0);
        assert!(v1 > 0.0);
        assert!((volume("Hola ñandú", 4.0) / v1 - 2.0).abs() < 1e-3);
    }

    #[test]
    fn counters_are_holes() {
        // La «O» tiene un agujero: rellena tendría más volumen.
        let o = volume("O", 1.0);
        let polygons = outlines("O", &inter(), 10.0, Align::Left).unwrap();
        assert_eq!(polygons.len(), 2);
        let outer = polygons.iter().max_by_key(|p| p.len()).unwrap();
        let filled = csg::extrude_polygons(std::slice::from_ref(outer), 1.0).unwrap().volume().abs();
        assert!(o < filled * 0.8, "O {o}, rellena {filled}");
    }

    #[test]
    fn capitals_have_the_requested_height() {
        let mesh = mesh("H", &inter(), 10.0, 1.0, Align::Left).unwrap();
        let (min, max) = mesh.bounding_box();
        assert!((max.y - min.y - 10.0).abs() < 0.05, "alto {}", max.y - min.y);
        assert!((max.z - min.z - 1.0).abs() < 1e-4);
    }

    #[test]
    fn lines_stack_and_align() {
        let one = outlines("A", &inter(), 10.0, Align::Left).unwrap();
        let two = outlines("A\nA", &inter(), 10.0, Align::Left).unwrap();
        assert_eq!(two.len(), one.len() * 2);
        let right = outlines("AAA\nA", &inter(), 10.0, Align::Right).unwrap();
        let max_x = |polys: &[Vec<[f64; 2]>]| polys.iter().flatten().map(|p| p[0]).fold(f64::MIN, f64::max);
        // Alineado a la derecha, ninguna línea pasa de x = 0 (salvo el lado del glifo).
        assert!(max_x(&right) <= 0.5);
    }

    #[test]
    fn default_font_renders() {
        // Con o sin fuentes en el sistema, la fuente por defecto sirve.
        let font = default_font();
        eprintln!("{} familias; por defecto {font:?}", families().len());
        assert!(mesh("Ab", &font, 10.0, 1.0, Align::Center).is_some_and(|m| m.topology().is_closed()));
        assert!(families().iter().any(|f| f.faces.contains(&font)));
    }

    #[test]
    fn loading_a_file_adds_its_faces() {
        let faces = load_file(Path::new("assets/fonts/Inter-SemiBold.ttf")).unwrap();
        assert!(faces.iter().any(|f| f.family.starts_with("Inter")));
        assert!(load_file(Path::new("samples/cubo.stl")).is_err());
    }

    #[test]
    fn blank_text_has_no_mesh() {
        assert!(mesh("", &inter(), 10.0, 1.0, Align::Left).is_none());
        assert!(mesh("   \n ", &inter(), 10.0, 1.0, Align::Left).is_none());
    }
}
