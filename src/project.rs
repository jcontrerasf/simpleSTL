//! Archivo de proyecto `.sstl`: la escena completa, editable al reabrirla.
//!
//! Es un ZIP con `project.json` (objetos, poses, colores, parámetros de primitiva,
//! reglas) y una malla binaria por geometría distinta en `meshes/<k>.bin`. Los objetos que
//! comparten malla (clones) la guardan una sola vez y al cargar vuelven a compartirla.
//! Se guarda el estado actual: las booleanas y cortes aplicados ya están en la malla.
//!
//! Malla: little-endian, `u32` vértices, `u32` triángulos, luego `[f32; 3]` por vértice y
//! `[u32; 3]` por triángulo. Se guarda exacta (reexportar a STL volvería a unir vértices).

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use three_d::{Quat, vec3};

use crate::i18n::tr;
use crate::manipulator::Pose;
use crate::measure::{Axis, Ruler};
use crate::mesh::MeshData;
use crate::primitives::Primitive;

pub const EXTENSION: &str = "sstl";
const FORMAT: &str = "simplestl-project";
const VERSION: u32 = 1;
const MANIFEST: &str = "project.json";

/// Un objeto de la escena tal como se guarda y se restaura.
#[derive(Clone, Debug)]
pub struct ObjectData {
    pub name: String,
    /// Malla en coordenadas locales; `pose` la ubica en el mundo.
    pub mesh: Arc<MeshData>,
    pub pose: Pose,
    pub color: [u8; 3],
    pub visible: bool,
    pub opacity: f32,
    pub primitive: Option<Primitive>,
}

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub objects: Vec<ObjectData>,
    pub rulers: Vec<Ruler>,
    pub primitive_count: usize,
    pub selected: Option<usize>,
    pub also: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: String,
    version: u32,
    objects: Vec<ObjectEntry>,
    #[serde(default)]
    rulers: Vec<RulerEntry>,
    #[serde(default)]
    primitive_count: usize,
    #[serde(default)]
    selected: Option<usize>,
    #[serde(default)]
    also: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
struct ObjectEntry {
    name: String,
    /// Índice de la malla en `meshes/`.
    mesh: usize,
    pose: PoseEntry,
    color: [u8; 3],
    visible: bool,
    opacity: f32,
    primitive: Option<Primitive>,
}

#[derive(Serialize, Deserialize)]
struct PoseEntry {
    translation: [f32; 3],
    /// Cuaternión (w, x, y, z).
    rotation: [f32; 4],
    scale: [f32; 3],
}

impl From<Pose> for PoseEntry {
    fn from(p: Pose) -> Self {
        let (t, q, s) = (p.translation, p.rotation, p.scale);
        Self { translation: [t.x, t.y, t.z], rotation: [q.s, q.v.x, q.v.y, q.v.z], scale: [s.x, s.y, s.z] }
    }
}

impl From<&PoseEntry> for Pose {
    fn from(p: &PoseEntry) -> Self {
        let ([tx, ty, tz], [w, x, y, z], [sx, sy, sz]) = (p.translation, p.rotation, p.scale);
        Pose { translation: vec3(tx, ty, tz), rotation: Quat::new(w, x, y, z), scale: vec3(sx, sy, sz) }
    }
}

#[derive(Serialize, Deserialize)]
struct RulerEntry {
    origin: [f32; 3],
    axis: char,
    sign: f32,
    length: f32,
    /// Marcas cada tantos mm (`null`: sin ellas).
    spacing: Option<f32>,
    /// Partes iguales en que se divide (`null`: sin división).
    #[serde(default)]
    divisions: Option<u32>,
}

impl From<&Ruler> for RulerEntry {
    fn from(r: &Ruler) -> Self {
        let axis = match r.axis {
            Axis::X => 'x',
            Axis::Y => 'y',
            Axis::Z => 'z',
        };
        let o = r.origin;
        Self { origin: [o.x, o.y, o.z], axis, sign: r.sign, length: r.length, spacing: r.spacing, divisions: r.divisions }
    }
}

impl RulerEntry {
    fn to_ruler(&self) -> Option<Ruler> {
        let axis = match self.axis {
            'x' => Axis::X,
            'y' => Axis::Y,
            'z' => Axis::Z,
            _ => return None,
        };
        let [x, y, z] = self.origin;
        let valid = self.origin.iter().all(|c| c.is_finite()) && self.length.is_finite() && self.length > 0.0;
        valid.then(|| Ruler {
            origin: vec3(x, y, z),
            axis,
            sign: if self.sign < 0.0 { -1.0 } else { 1.0 },
            length: self.length,
            spacing: self.spacing.filter(|s| s.is_finite()).map(|s| s.max(crate::measure::MIN_SPACING)),
            divisions: self.divisions.map(|n| n.clamp(*crate::measure::DIVISIONS.start(), *crate::measure::DIVISIONS.end())),
        })
    }
}

fn mesh_path(k: usize) -> String {
    format!("meshes/{k}.bin")
}

fn write_mesh(mesh: &MeshData, out: &mut impl Write) -> std::io::Result<()> {
    out.write_all(&(mesh.vertices.len() as u32).to_le_bytes())?;
    out.write_all(&(mesh.triangles.len() as u32).to_le_bytes())?;
    for v in &mesh.vertices {
        for c in v {
            out.write_all(&c.to_le_bytes())?;
        }
    }
    for t in &mesh.triangles {
        for i in t {
            out.write_all(&i.to_le_bytes())?;
        }
    }
    Ok(())
}

fn read_mesh(bytes: &[u8]) -> Option<MeshData> {
    let mut words = bytes.as_chunks::<4>().0.iter().copied();
    let nv = u32::from_le_bytes(words.next()?) as usize;
    let nt = u32::from_le_bytes(words.next()?) as usize;
    if bytes.len() != 8 + 12 * nv + 12 * nt {
        return None;
    }
    let mut f = || f32::from_le_bytes(words.next().unwrap());
    let vertices: Vec<[f32; 3]> = (0..nv).map(|_| [f(), f(), f()]).collect();
    let mut u = || u32::from_le_bytes(words.next().unwrap());
    let triangles: Vec<[u32; 3]> = (0..nt).map(|_| [u(), u(), u()]).collect();
    if triangles.iter().flatten().any(|&i| i as usize >= nv) {
        return None;
    }
    Some(MeshData { vertices, triangles })
}

pub fn save(path: &Path, project: &Project) -> Result<(), String> {
    let write_error = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("error al escribir", "write error"));

    // Una malla por `Arc` distinto, en el orden en que aparecen.
    let mut index: HashMap<*const MeshData, usize> = HashMap::new();
    let mut meshes: Vec<&MeshData> = Vec::new();
    let objects = project
        .objects
        .iter()
        .map(|o| {
            let mesh = *index.entry(Arc::as_ptr(&o.mesh)).or_insert_with(|| {
                meshes.push(&o.mesh);
                meshes.len() - 1
            });
            ObjectEntry {
                name: o.name.clone(),
                mesh,
                pose: o.pose.into(),
                color: o.color,
                visible: o.visible,
                opacity: o.opacity,
                primitive: o.primitive.clone(),
            }
        })
        .collect();
    let manifest = Manifest {
        format: FORMAT.into(),
        version: VERSION,
        objects,
        rulers: project.rulers.iter().map(RulerEntry::from).collect(),
        primitive_count: project.primitive_count,
        selected: project.selected,
        also: project.also.clone(),
    };

    // Se escribe a un temporal y se renombra, para no dejar a medias un proyecto existente.
    let tmp = path.with_extension(format!("{EXTENSION}.tmp"));
    let result = (|| {
        let file = File::create(&tmp).map_err(|e| format!("{}: {e}", tr("no se pudo crear", "could not create")))?;
        let mut zip = zip::ZipWriter::new(BufWriter::new(file));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(MANIFEST, options).map_err(|e| write_error(&e))?;
        serde_json::to_writer_pretty(&mut zip, &manifest).map_err(|e| write_error(&e))?;
        for (k, mesh) in meshes.iter().enumerate() {
            zip.start_file(mesh_path(k), options).map_err(|e| write_error(&e))?;
            write_mesh(mesh, &mut zip).map_err(|e| write_error(&e))?;
        }
        let mut out = zip.finish().map_err(|e| write_error(&e))?;
        out.flush().map_err(|e| write_error(&e))?;
        std::fs::rename(&tmp, path).map_err(|e| write_error(&e))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn load(path: &Path) -> Result<Project, String> {
    let invalid = |detail: &dyn std::fmt::Display| format!("{}: {detail}", tr("proyecto inválido", "invalid project"));
    let file = File::open(path).map_err(|e| format!("{}: {e}", tr("no se pudo abrir", "could not open")))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| invalid(&e))?;

    let manifest: Manifest = {
        let entry = zip.by_name(MANIFEST).map_err(|e| invalid(&e))?;
        serde_json::from_reader(entry).map_err(|e| invalid(&e))?
    };
    if manifest.format != FORMAT {
        return Err(invalid(&manifest.format));
    }
    if manifest.version > VERSION {
        return Err(tr(
            "el proyecto es de una versión más nueva de simpleSTL",
            "the project is from a newer version of simpleSTL",
        )
        .into());
    }

    let mut meshes: HashMap<usize, Arc<MeshData>> = HashMap::new();
    let mut objects = Vec::with_capacity(manifest.objects.len());
    for entry in manifest.objects {
        let mesh = match meshes.get(&entry.mesh) {
            Some(mesh) => mesh.clone(),
            None => {
                let name = mesh_path(entry.mesh);
                let mut bytes = Vec::new();
                zip.by_name(&name).map_err(|e| invalid(&e))?.read_to_end(&mut bytes).map_err(|e| invalid(&e))?;
                let mesh = Arc::new(read_mesh(&bytes).ok_or_else(|| invalid(&name))?);
                meshes.insert(entry.mesh, mesh.clone());
                mesh
            }
        };
        let mut primitive = entry.primitive;
        // Una fuente que ya no está se cambia por la de siempre; la malla guardada no cambia
        // hasta que se edite el texto.
        if let Some(Primitive::Text { font, .. }) = &mut primitive
            && font.path.as_ref().is_some_and(|p| !p.exists())
        {
            *font = crate::text::default_font();
        }
        objects.push(ObjectData {
            name: entry.name,
            mesh,
            pose: Pose::from(&entry.pose),
            color: entry.color,
            visible: entry.visible,
            opacity: entry.opacity,
            primitive,
        });
    }
    let n = objects.len();
    Ok(Project {
        objects,
        rulers: manifest.rulers.iter().filter_map(RulerEntry::to_ruler).collect(),
        primitive_count: manifest.primitive_count,
        selected: manifest.selected.filter(|&i| i < n),
        also: manifest.also.into_iter().filter(|&i| i < n).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svg::Shape;
    use crate::text::{Align, FontSpec};

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simplestl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn object(name: &str, mesh: Arc<MeshData>, primitive: Option<Primitive>) -> ObjectData {
        let mut pose = Pose::at(vec3(1.0, 2.0, 3.0));
        pose.rotation = Quat::new(0.5, 0.5, 0.5, 0.5);
        pose.scale = vec3(1.0, 2.0, 0.5);
        ObjectData { name: name.into(), mesh, pose, color: [10, 20, 30], visible: false, opacity: 0.35, primitive }
    }

    #[test]
    fn roundtrip_keeps_objects_and_shares_meshes() {
        let cube = Arc::new(MeshData::load_stl(Path::new("samples/cubo.stl")).unwrap());
        let box_prim = Primitive::Box { size: [20.0, 10.0, 5.0] };
        let text = Primitive::Text {
            text: "Hola".into(),
            font: FontSpec { family: "Inter".into(), style: "Regular".into(), path: None, index: 0 },
            height: 10.0,
            depth: 2.0,
            align: Align::Right,
        };
        let shape = Arc::new(Shape {
            name: "logo".into(),
            polygons: vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 5.0]]],
            size: [10.0, 5.0],
        });
        let svg = Primitive::Svg { shape, width: 30.0, depth: 1.5 };
        let project = Project {
            objects: vec![
                object("cubo.stl", cube.clone(), None),
                object("cubo.stl (1)", cube.clone(), None),
                object("Cubo 1", Arc::new(box_prim.mesh().unwrap()), Some(box_prim.clone())),
                object("Texto 2", cube.clone(), Some(text.clone())),
                object("logo", cube.clone(), Some(svg.clone())),
            ],
            rulers: vec![Ruler { origin: vec3(1.0, 0.0, 0.0), axis: Axis::Y, sign: -1.0, length: 50.0, spacing: Some(5.0), divisions: Some(3) }],
            primitive_count: 2,
            selected: Some(2),
            also: vec![0, 99],
        };
        let path = temp_path("roundtrip.sstl");
        save(&path, &project).unwrap();

        // Dos mallas distintas: el cubo (compartido por cuatro objetos) y la caja.
        let zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert_eq!(zip.file_names().filter(|n| n.as_ref().is_ok_and(|n| n.starts_with("meshes/"))).count(), 2);

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.objects.len(), 5);
        for (a, b) in project.objects.iter().zip(&loaded.objects) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.pose, b.pose);
            assert_eq!(a.color, b.color);
            assert_eq!(a.visible, b.visible);
            assert_eq!(a.opacity, b.opacity);
            assert_eq!(a.primitive, b.primitive);
            assert_eq!(a.mesh.vertices, b.mesh.vertices);
            assert_eq!(a.mesh.triangles, b.mesh.triangles);
        }
        assert!(Arc::ptr_eq(&loaded.objects[0].mesh, &loaded.objects[1].mesh));
        assert!(!Arc::ptr_eq(&loaded.objects[0].mesh, &loaded.objects[2].mesh));
        assert_eq!(loaded.rulers.len(), 1);
        assert_eq!(loaded.rulers[0], project.rulers[0]);
        assert_eq!(loaded.primitive_count, 2);
        assert_eq!(loaded.selected, Some(2));
        assert_eq!(loaded.also, vec![0]);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn rulers_from_version_without_divisions_still_load() {
        let entry: RulerEntry =
            serde_json::from_str(r#"{"origin":[0,0,0],"axis":"x","sign":1,"length":20,"spacing":5}"#).unwrap();
        let ruler = entry.to_ruler().unwrap();
        assert_eq!((ruler.spacing, ruler.divisions), (Some(5.0), None));
    }

    #[test]
    fn rejects_garbage_and_bad_meshes() {
        let path = temp_path("garbage.sstl");
        std::fs::write(&path, b"esto no es un zip").unwrap();
        assert!(load(&path).is_err());
        std::fs::remove_file(&path).unwrap();

        let bad = MeshData { vertices: vec![[0.0; 3]; 3], triangles: vec![[0, 1, 7]] };
        let mut bytes = Vec::new();
        write_mesh(&bad, &mut bytes).unwrap();
        assert!(read_mesh(&bytes).is_none());
        assert!(read_mesh(&bytes[..bytes.len() - 1]).is_none());
        let good = MeshData { vertices: vec![[0.0; 3]; 3], triangles: vec![[0, 1, 2]] };
        bytes.clear();
        write_mesh(&good, &mut bytes).unwrap();
        assert_eq!(read_mesh(&bytes).unwrap().triangles, good.triangles);
    }
}
