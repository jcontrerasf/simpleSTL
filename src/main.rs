// En Windows (release) no abrir una consola junto a la ventana.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod camera;
mod csg;
mod dialog;
mod ground;
mod history;
mod i18n;
mod icons;
mod manipulator;
mod measure;
mod mesh;
mod outline;
mod place_on_face;
mod primitives;
mod project;
mod repair;
mod section;
mod snap;
mod svg;
mod text;
mod theme;
mod toolbar;
mod viewcube;

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use three_d::egui;
use three_d::*;

use camera::CameraController;
use csg::BooleanOp;
use ground::Ground;
use history::History;
use i18n::{Lang, tr};
use manipulator::{GizmoSetup, Manipulator, Pose};
use measure::{Axis, Measurement, Ruler};
use mesh::{MeshData, Topology};
use place_on_face::{Facet, Facets};
use primitives::Primitive;
use project::Project;
use section::Polyline;
use snap::{Features, Snap};
use theme::pal;
use toolbar::Tool;

const PALETTE: [[u8; 3]; 6] = [
    [120, 160, 220],
    [220, 140, 90],
    [120, 190, 120],
    [200, 120, 180],
    [210, 190, 100],
    [110, 190, 200],
];

struct SceneObject {
    name: String,
    /// Malla en coordenadas locales, centrada en el origen; `pose` la ubica en el mundo.
    /// Compartida (`Arc`) con las instantáneas del historial y con los clones.
    mesh: Arc<MeshData>,
    pose: Pose,
    /// Caja envolvente en el mundo, recalculada al cambiar la pose.
    world_bbox: (Vec3, Vec3),
    topology: Topology,
    model: Gm<Mesh, PhysicalMaterial>,
    color: [u8; 3],
    visible: bool,
    /// 1 = opaco; menos deja ver lo que hay adentro o detrás (p. ej. antes de una booleana).
    opacity: f32,
    /// Parámetros si es una primitiva; permiten cambiarle el tamaño.
    primitive: Option<Primitive>,
    /// Rasgos para el snap (esquinas, aristas, centros), en coordenadas locales. Se
    /// calculan la primera vez que se necesitan.
    features: OnceCell<Features>,
}

impl SceneObject {
    /// `mesh` viene en coordenadas del mundo; se centra y el desplazamiento pasa a la pose.
    fn new(context: &Context, name: String, mesh: MeshData, color: [u8; 3]) -> Self {
        let (min, max) = mesh.bounding_box();
        let center = (min + max) * 0.5;
        Self::from_local(context, name, Arc::new(mesh.transformed(|p| p - center)), Pose::at(center), color)
    }

    /// `mesh` en coordenadas locales (centrada en el origen), ubicada en el mundo por `pose`.
    fn from_local(context: &Context, name: String, mesh: Arc<MeshData>, pose: Pose, color: [u8; 3]) -> Self {
        let material = PhysicalMaterial::new_opaque(
            context,
            &CpuMaterial {
                albedo: Srgba::new_opaque(color[0], color[1], color[2]),
                roughness: 0.7,
                metallic: 0.0,
                ..Default::default()
            },
        );
        let model = Gm::new(Mesh::new(context, &mesh.to_cpu_mesh()), material);
        let mut obj = Self {
            name,
            topology: mesh.topology(),
            mesh,
            pose,
            world_bbox: (vec3(0.0, 0.0, 0.0), vec3(0.0, 0.0, 0.0)),
            model,
            color,
            visible: true,
            opacity: 1.0,
            primitive: None,
            features: OnceCell::new(),
        };
        obj.set_pose(pose);
        obj
    }

    fn features(&self) -> &Features {
        self.features.get_or_init(|| snap::features(&self.mesh))
    }

    /// Reemplaza la malla local (p. ej. al cambiar el tamaño de una primitiva) sin mover la pose.
    fn set_local_mesh(&mut self, context: &Context, mesh: MeshData) {
        self.model.geometry = Mesh::new(context, &mesh.to_cpu_mesh());
        self.topology = mesh.topology();
        self.mesh = Arc::new(mesh);
        self.features = OnceCell::new();
        self.set_pose(self.pose);
    }

    fn set_pose(&mut self, pose: Pose) {
        self.pose = pose;
        self.model.set_transformation(pose.matrix());
        self.world_bbox = self.world_mesh().bounding_box();
    }

    /// Malla en coordenadas del mundo: lo que usan booleanas, cortes y exportación.
    fn world_mesh(&self) -> MeshData {
        self.mesh.transformed(|p| self.pose.apply(p))
    }

    fn set_color(&mut self, color: [u8; 3]) {
        self.color = color;
        let alpha = self.model.material.albedo.a;
        self.model.material.albedo = Srgba::new(color[0], color[1], color[2], alpha);
    }

    /// Opacidad entre `MIN_OPACITY` y 1. Un objeto translúcido se dibuja después de los
    /// opacos, sin escribir profundidad y solo con sus caras delanteras: así se ve lo que
    /// tiene adentro sin el enredo de sus propias caras traseras.
    fn set_opacity(&mut self, opacity: f32) {
        self.opacity = opacity.clamp(MIN_OPACITY, 1.0);
        let transparent = self.opacity < 1.0;
        let material = &mut self.model.material;
        material.albedo.a = (self.opacity * 255.0).round() as u8;
        material.is_transparent = transparent;
        material.render_states = if transparent {
            RenderStates { write_mask: WriteMask::COLOR, blend: Blend::TRANSPARENCY, cull: Cull::Back, ..Default::default() }
        } else {
            RenderStates::default()
        };
    }

    /// Aclara un poco los objetos seleccionados (sin cambiar su tono).
    fn set_highlight(&mut self, on: bool) {
        self.model.material.emissive = if on { HIGHLIGHT } else { Srgba::BLACK };
    }
}

const HIGHLIGHT: Srgba = Srgba::new_opaque(48, 48, 48);

/// Opacidad mínima: más transparente el objeto casi no se ve.
const MIN_OPACITY: f32 = 0.1;
/// Opacidad del botón de la lista que transparenta un objeto.
const SEE_THROUGH: f32 = 0.35;

/// Índice de un objeto después de quitar el objeto `removed` de la lista: los posteriores
/// se corren en uno; `None` si era el quitado.
fn shift_after_remove(index: usize, removed: usize) -> Option<usize> {
    match index.cmp(&removed) {
        std::cmp::Ordering::Less => Some(index),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(index - 1),
    }
}

/// Nombre del resultado de una booleana: «A − B − C», o «A − 4 objetos» si son muchos.
fn combined_name(names: &[&str], op: BooleanOp) -> String {
    let symbol = op.symbol();
    match names {
        [first, rest @ ..] if rest.len() > 2 => {
            format!("{first} {symbol} {} {}", rest.len(), tr("objetos", "objects"))
        }
        _ => names.join(&format!(" {symbol} ")),
    }
}

/// Qué operandos tenía una booleana: con la operación, es la clave de su vista previa.
#[derive(Clone, PartialEq)]
struct Operands(Vec<(usize, *const MeshData, Pose)>);

/// Resultado de una booleana de la selección (calculado en otro hilo) y su tiempo.
type BooleanResult = (Result<Option<MeshData>, String>, Duration);

enum PreviewState {
    Computing(Receiver<BooleanResult>),
    /// `model` es el resultado listo para dibujar en lugar de los operandos (`None` si es
    /// vacío o falló).
    Done { result: BooleanResult, model: Option<Box<Gm<Mesh, PhysicalMaterial>>> },
}

/// Vista previa de una booleana sobre la selección, al pasar el ratón por su botón.
struct BooleanPreview {
    op: BooleanOp,
    operands: Operands,
    state: PreviewState,
}

const AXES: [&str; 3] = ["X", "Y", "Z"];

/// Qué hacer con las rutas que devuelve el diálogo de archivos abierto (ver `dialog`).
/// Las exportaciones guardan lo que había al pedirlas.
enum FileAction {
    Open,
    ExportStl(MeshData),
    ExportSection(SectionExport),
    /// Fuente para el texto con este índice.
    LoadFont(usize),
    ImportSvg,
    /// Guardar el proyecto (los datos y el estado de la escena al pedirlo).
    SaveProject(Project, SceneState),
}

/// Secciones listas para escribir: contornos en los ejes del plano y su caja común.
struct SectionExport {
    sections: Vec<Vec<section::Loop2>>,
    min: [f32; 2],
    max: [f32; 2],
}

struct App {
    context: Context,
    objects: Vec<SceneObject>,
    selected: Option<usize>,
    /// Los demás objetos seleccionados (Ctrl/Shift+clic), en el orden en que se eligieron.
    /// `selected` es la base: las herramientas actúan sobre ella y Restar le quita los demás.
    also: Vec<usize>,
    status: String,
    /// Vistas previas de las booleanas de la selección actual (a lo más una por operación).
    previews: Vec<BooleanPreview>,
    /// Despierta el loop cuando termina el cálculo de una vista previa.
    proxy: winit::event_loop::EventLoopProxy<()>,
    /// Herramienta activa de la barra superior (solo con un objeto seleccionado).
    tool: Option<Tool>,
    /// Plano de corte: `translation` es un punto del plano y `rotation * Z` su normal.
    cut_pose: Pose,
    /// Caras para "Apoyar en cara" del objeto seleccionado.
    facets: Option<FacetCache>,
    history: History<SceneState>,
    /// Último estado confirmado; el historial guarda los anteriores.
    committed: SceneState,
    /// "Apoyar en cara" también alinea el objeto con X/Y (ver `placement_rotation`).
    align_on_place: bool,
    /// Para numerar las primitivas agregadas ("Cubo 1", "Esfera 2", …).
    primitive_count: usize,
    grid_spacing: f32,
    /// Objeto que se está renombrando en la lista, con el texto en edición.
    renaming: Option<(usize, String)>,
    /// El campo de renombrar debe tomar el foco en el próximo cuadro (solo al abrirse:
    /// pedirlo siempre impediría que Enter lo suelte y confirme).
    rename_needs_focus: bool,
    /// Medición de la herramienta Medir (una sola; se borra al salir de la herramienta).
    measurement: Measurement,
    /// Eje fijado para medir y poner reglas; `None` usa el dominante.
    axis_lock: Option<Axis>,
    /// Reglas en la escena (no entran en el historial).
    rulers: Vec<Ruler>,
    /// Primer punto de la regla que se está poniendo.
    ruler_start: Option<Vec3>,
    /// Marcas de las reglas nuevas: cada `ruler_spacing` y/o en `ruler_divisions` partes.
    ruler_spacing: f32,
    ruler_marks: bool,
    ruler_divisions: u32,
    ruler_split: bool,
    /// Punto con snap bajo el cursor (con Medir o Regla activas).
    hover_snap: Option<Snap>,
    /// Pose del objeto al empezar el arrastre con Mover, y la pose "cruda" que entrega el
    /// gizmo (sin enganchar a las reglas). El gizmo aplica incrementos a la pose que recibe,
    /// así que debe seguir recibiendo la cruda o el objeto se desfasaría del cursor.
    drag_start: Option<Pose>,
    drag_raw: Option<Pose>,
    /// Marcas de regla a las que está enganchado el objeto que se arrastra.
    snapped_marks: Vec<Vec3>,
    /// Escalar bloquea la proporción: cualquier eje escala los tres por igual.
    scale_locked: bool,
    /// Clonar en matriz abierto en el panel (para el objeto seleccionado).
    array: Option<ArrayParams>,
    /// Exportar secciones paralelas cada `section_step` mm en vez de solo la del plano.
    section_multi: bool,
    section_step: f32,
    /// Contorno del plano de corte sobre el objeto, para la vista previa.
    section_preview: Option<SectionPreview>,
    /// Archivo del proyecto abierto o guardado por última vez.
    project_path: Option<PathBuf>,
    /// Escena al guardar o abrir el proyecto, para saber si hay cambios sin guardar.
    saved: SceneState,
}

/// Contorno de la sección en el plano de corte, recalculado solo si cambia el plano, el
/// objeto o su pose.
struct SectionPreview {
    key: (usize, *const MeshData, Pose, Pose),
    loops: Vec<Polyline>,
}

/// Parámetros de "Clonar en matriz": copias en columnas (X) × filas (Y), separadas por un
/// hueco libre entre las cajas envolventes.
#[derive(Clone, Copy, Debug)]
struct ArrayParams {
    object: usize,
    columns: u32,
    rows: u32,
    gap_x: f32,
    gap_y: f32,
}

/// Desplazamientos de las copias de una matriz respecto del original, que ocupa la celda
/// (0, 0); la grilla crece hacia +X y +Y.
fn array_offsets(columns: u32, rows: u32, size: Vec3, gap_x: f32, gap_y: f32) -> Vec<Vec3> {
    let (step_x, step_y) = (size.x + gap_x, size.y + gap_y);
    (0..rows)
        .flat_map(|row| (0..columns).map(move |col| (col, row)))
        .filter(|&cell| cell != (0, 0))
        .map(|(col, row)| vec3(col as f32 * step_x, row as f32 * step_y, 0.0))
        .collect()
}

/// Escala mínima por eje (0.1 %).
const MIN_SCALE: f32 = 0.001;

/// Factor uniforme de un arrastre de escala con la proporción bloqueada: el del eje que
/// más cambió respecto del inicio.
fn uniform_factor(start: Vec3, new: Vec3) -> f32 {
    [new.x / start.x, new.y / start.y, new.z / start.z]
        .into_iter()
        .max_by(|a, b| (a - 1.0).abs().total_cmp(&(b - 1.0).abs()))
        .unwrap_or(1.0)
}

/// Lo que el historial guarda de cada objeto. La malla se comparte (`Arc`), así que una
/// instantánea no copia geometría.
#[derive(Clone)]
struct ObjectState {
    name: String,
    mesh: Arc<MeshData>,
    pose: Pose,
    color: [u8; 3],
    visible: bool,
    opacity: f32,
    primitive: Option<Primitive>,
}

impl ObjectState {
    fn same_as(&self, other: &ObjectState) -> bool {
        Arc::ptr_eq(&self.mesh, &other.mesh)
            && self.name == other.name
            && self.pose == other.pose
            && self.color == other.color
            && self.visible == other.visible
            && self.opacity == other.opacity
            && self.primitive == other.primitive
    }
}

#[derive(Clone)]
struct SceneState {
    objects: Vec<ObjectState>,
    /// Se restaura al deshacer, pero seleccionar por sí solo no crea un paso de historial.
    selected: Option<usize>,
    also: Vec<usize>,
}

impl SceneState {
    fn same_scene(&self, other: &SceneState) -> bool {
        self.objects.len() == other.objects.len() && self.objects.iter().zip(&other.objects).all(|(a, b)| a.same_as(b))
    }
}

/// Caras de "Apoyar en cara" calculadas para un objeto en una pose dada, con su dibujo.
struct FacetCache {
    object: usize,
    pose: Pose,
    facets: Facets,
    overlays: Vec<Gm<Mesh, ColorMaterial>>,
    hovered: Option<usize>,
}

const FACET_COLOR: Srgba = Srgba::new(255, 150, 40, 90);
const FACET_HOVER_COLOR: Srgba = Srgba::new(255, 220, 60, 200);

/// Superposición translúcida de una cara, levantada `lift` sobre la superficie para no
/// pelear en profundidad con la malla.
fn facet_overlay(context: &Context, facet: &Facet, lift: f32) -> Gm<Mesh, ColorMaterial> {
    let offset = facet.normal * lift;
    let positions = facet.triangles.iter().flat_map(|t| t.map(|p| p + offset)).collect();
    let cpu = CpuMesh { positions: Positions::F32(positions), ..Default::default() };
    Gm::new(
        Mesh::new(context, &cpu),
        ColorMaterial::new_transparent(context, &CpuMaterial { albedo: FACET_COLOR, ..Default::default() }),
    )
}

/// Plano de corte ya resuelto en coordenadas del mundo.
struct CutPlane {
    object: usize,
    normal: [f64; 3],
    offset: f64,
    /// Transformación del cuadrado unitario de `CpuMesh::square()` para la vista previa.
    transform: Mat4,
}

impl App {
    fn next_color(&self) -> [u8; 3] {
        PALETTE[self.objects.len() % PALETTE.len()]
    }

    fn add_object(&mut self, name: String, mesh: MeshData) {
        let color = self.next_color();
        self.objects.push(SceneObject::new(&self.context, name, mesh, color));
        self.select_only(Some(self.objects.len() - 1));
    }

    /// Agrega una primitiva apoyada en z = 0, a la derecha de lo que ya hay en la escena.
    fn add_primitive(&mut self, primitive: Primitive) {
        let Some(mesh) = primitive.mesh() else {
            self.status = match i18n::current() {
                Lang::Es => format!("No se pudo generar {}", primitive.label()),
                Lang::En => format!("Could not generate {}", primitive.label()),
            };
            return;
        };
        let (local_min, local_max) = mesh.bounding_box();
        let width = local_max.x - local_min.x;
        let x = match self.bounding_box() {
            Some((_, scene_max)) => scene_max.x + width * 0.7,
            None => 0.0,
        };
        let pose = Pose::at(vec3(x, 0.0, -local_min.z));
        self.primitive_count += 1;
        let name = match &primitive {
            Primitive::Svg { shape, .. } => shape.name.clone(),
            _ => format!("{} {}", primitive.label(), self.primitive_count),
        };
        let mut obj = SceneObject::from_local(&self.context, name, Arc::new(mesh), pose, self.next_color());
        obj.primitive = Some(primitive);
        self.status = match i18n::current() {
            Lang::Es => format!("Agregado {}", obj.name),
            Lang::En => format!("Added {}", obj.name),
        };
        self.objects.push(obj);
        self.select_only(Some(self.objects.len() - 1));
    }

    /// Cambia los parámetros de una primitiva manteniendo su base a la misma altura.
    fn resize_primitive(&mut self, object: usize, primitive: Primitive) {
        let Some(mesh) = primitive.mesh() else { return };
        let obj = &mut self.objects[object];
        let bottom = obj.world_bbox.0.z;
        obj.set_local_mesh(&self.context, mesh);
        obj.primitive = Some(primitive);
        let mut pose = obj.pose;
        pose.translation.z += bottom - obj.world_bbox.0.z;
        obj.set_pose(pose);
        // La malla cambió aunque la pose no: las caras calculadas ya no valen.
        self.facets = None;
    }

    /// Agrega un archivo de fuente y, si el objeto sigue siendo un texto, lo pasa a esa fuente.
    fn load_font(&mut self, object: usize, path: &Path) {
        let faces = match text::load_file(path) {
            Ok(faces) => faces,
            Err(e) => {
                self.status = format!("{}: {e}", tr("No se pudo cargar la fuente", "Could not load the font"));
                return;
            }
        };
        // De una colección se usa la primera cara regular, si la hay.
        let font = faces.iter().find(|f| f.style == "Regular").unwrap_or(&faces[0]).clone();
        self.status = format!("{} {} {}", tr("Fuente cargada:", "Font loaded:"), font.family, font.style);
        if let Some(Primitive::Text { text, height, depth, align, .. }) = self.objects.get(object).and_then(|o| o.primitive.clone()) {
            self.resize_primitive(object, Primitive::Text { text, font, height, depth, align });
        }
    }

    /// Agrega un dibujo SVG extruido, a su tamaño natural si es razonable.
    fn import_svg(&mut self, path: &Path) {
        match svg::load_file(path) {
            Ok(shape) => {
                let width = shape.default_width();
                self.add_primitive(Primitive::Svg { shape, width, depth: 2.0 });
            }
            Err(e) => self.status = format!("{} {}: {e}", tr("Error en", "Error in"), path.display()),
        }
    }

    /// Agrega una copia del objeto desplazada `offset` y devuelve su índice.
    fn add_copy(&mut self, object: usize, offset: Vec3) -> usize {
        let original = &self.objects[object];
        let mut pose = original.pose;
        pose.translation += offset;
        let name = copy_name(&original.name, self.objects.iter().map(|o| o.name.as_str()));
        let (mesh, primitive, opacity) = (original.mesh.clone(), original.primitive.clone(), original.opacity);
        let mut copy = SceneObject::from_local(&self.context, name, mesh, pose, self.next_color());
        copy.primitive = primitive;
        copy.set_opacity(opacity);
        self.objects.push(copy);
        self.objects.len() - 1
    }

    /// Copia del objeto, desplazada en X para que quede al lado del original.
    fn clone_object(&mut self, object: usize) {
        let (min, max) = self.objects[object].world_bbox;
        let copy = self.add_copy(object, vec3((max.x - min.x) * 1.1, 0.0, 0.0));
        self.status = match i18n::current() {
            Lang::Es => format!("Clonado como {}", self.objects[copy].name),
            Lang::En => format!("Cloned as {}", self.objects[copy].name),
        };
        self.select_only(Some(copy));
    }

    /// Crea las copias de "Clonar en matriz" y cierra su sección.
    fn create_array(&mut self) {
        let Some(params) = self.array.take() else { return };
        let Some(obj) = self.objects.get(params.object) else { return };
        let (min, max) = obj.world_bbox;
        let offsets = array_offsets(params.columns, params.rows, max - min, params.gap_x, params.gap_y);
        for &offset in &offsets {
            self.add_copy(params.object, offset);
        }
        let n = offsets.len();
        self.status = match i18n::current() {
            Lang::Es => format!("Creadas {n} copias de {}", self.objects[params.object].name),
            Lang::En => format!("Created {n} copies of {}", self.objects[params.object].name),
        };
        self.select_only(Some(params.object));
    }

    /// Cambia la escala del objeto manteniendo su base a la misma altura.
    fn set_scale(&mut self, object: usize, scale: Vec3) {
        let obj = &mut self.objects[object];
        let bottom = obj.world_bbox.0.z;
        let mut pose = obj.pose;
        pose.scale = vec3(scale.x.max(MIN_SCALE), scale.y.max(MIN_SCALE), scale.z.max(MIN_SCALE));
        obj.set_pose(pose);
        pose.translation.z += bottom - obj.world_bbox.0.z;
        obj.set_pose(pose);
    }

    /// Aplica la escala que entrega el gizmo; con la proporción bloqueada, cualquier asa
    /// escala los tres ejes por igual.
    fn drag_scale(&mut self, object: usize, raw: Pose) {
        let start = *self.drag_start.get_or_insert(self.objects[object].pose);
        self.drag_raw = Some(raw);
        let scale = if self.scale_locked { start.scale * uniform_factor(start.scale, raw.scale) } else { raw.scale };
        self.set_scale(object, scale);
    }

    /// Terminada una escala, la absorbe en los parámetros de la primitiva si la forma sigue
    /// siendo de ese tipo; si no, la pieza pasa a ser una malla común con su escala.
    fn settle_scale(&mut self) {
        let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) else { return };
        let Some(primitive) = &obj.primitive else { return };
        let s = obj.pose.scale;
        if s == vec3(1.0, 1.0, 1.0) {
            return;
        }
        match primitive.scaled([s.x, s.y, s.z]).and_then(|p| p.mesh().map(|m| (p, m))) {
            Some((scaled, mesh)) => {
                // Las mallas de las primitivas están centradas: la forma en el mundo no cambia.
                obj.pose.scale = vec3(1.0, 1.0, 1.0);
                obj.set_local_mesh(&self.context, mesh);
                obj.primitive = Some(scaled);
            }
            None => {
                obj.primitive = None;
                self.status = match i18n::current() {
                    Lang::Es => format!("{} ya no es una primitiva (escala no uniforme)", obj.name),
                    Lang::En => format!("{} is no longer a primitive (non-uniform scale)", obj.name),
                };
            }
        }
        self.facets = None;
    }

    fn load(&mut self, path: &Path) {
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
            return self.import_svg(path);
        }
        if is_project(path) {
            return self.open_project(path);
        }
        match MeshData::load_stl(path) {
            Ok(mesh) => {
                let name = path.file_name().map_or(tr("sin nombre", "unnamed").into(), |n| n.to_string_lossy().into_owned());
                let n = mesh.triangles.len();
                self.status = match i18n::current() {
                    Lang::Es => format!("Cargado {name} ({n} triángulos)"),
                    Lang::En => format!("Loaded {name} ({n} triangles)"),
                };
                self.add_object(name, mesh);
            }
            Err(e) => self.status = format!("{} {}: {e}", tr("Error en", "Error in"), path.display()),
        }
    }

    /// Plano de corte activo (solo con la herramienta Corte y un objeto seleccionado).
    fn cut_plane(&self) -> Option<CutPlane> {
        if self.tool != Some(Tool::Cut) {
            return None;
        }
        let object = self.selected?;
        let (min, max) = self.objects.get(object)?.world_bbox;
        let n = self.cut_pose.rotation * vec3(0.0, 0.0, 1.0);
        // El cuadrado base (2×2, normal +Z) se escala para cubrir el objeto.
        let size = (max - min).magnitude() * 0.6;
        Some(CutPlane {
            object,
            normal: [n.x as f64, n.y as f64, n.z as f64],
            offset: n.dot(self.cut_pose.translation) as f64,
            transform: self.cut_pose.matrix() * Mat4::from_scale(size),
        })
    }

    /// Ajustes al cambiar de herramienta o de objeto seleccionado.
    fn on_tool_or_selection_changed(&mut self) {
        // La medición y la regla a medio poner no sobreviven a un cambio de herramienta.
        if self.tool != Some(Tool::Measure) {
            self.measurement = Measurement::default();
        }
        if self.tool != Some(Tool::Ruler) {
            self.ruler_start = None;
        }
        if !matches!(self.tool, Some(Tool::Measure | Tool::Ruler)) {
            self.hover_snap = None;
        }
        if self.array.is_some_and(|a| Some(a.object) != self.selected) {
            self.array = None;
        }
        let Some(selected) = self.selected else {
            if self.tool.is_some_and(Tool::needs_object) {
                self.tool = None;
            }
            self.facets = None;
            return;
        };
        if self.tool == Some(Tool::Cut) {
            // Plano horizontal por el centro del objeto.
            let (min, max) = self.objects[selected].world_bbox;
            self.cut_pose = Pose::at((min + max) * 0.5);
        }
        self.facets = None;
    }

    /// Clic con Medir o Regla en un punto (ya con snap).
    fn new_ruler_spacing(&self) -> Option<f32> {
        self.ruler_marks.then_some(self.ruler_spacing)
    }

    fn new_ruler_divisions(&self) -> Option<u32> {
        self.ruler_split.then_some(self.ruler_divisions)
    }

    fn measure_click(&mut self, p: Vec3) {
        match self.tool {
            Some(Tool::Measure) => self.measurement.click(p),
            Some(Tool::Ruler) => match self.ruler_start.take() {
                None => self.ruler_start = Some(p),
                Some(start) => {
                    let axis = measure::axis_between(start, p, self.axis_lock);
                    match Ruler::between(start, p, axis, self.new_ruler_spacing(), self.new_ruler_divisions()) {
                        Some(ruler) => self.rulers.push(ruler),
                        // Segundo clic sin separarse en el eje: se vuelve a empezar desde ahí.
                        None => self.ruler_start = Some(p),
                    }
                }
            },
            _ => {}
        }
    }

    /// Esc: descarta el punto pendiente de Medir o Regla; si no lo hay, cierra la herramienta.
    fn escape(&mut self) {
        if self.ruler_start.take().is_some() {
            return;
        }
        if self.tool == Some(Tool::Measure) && self.measurement.a.is_some() && self.measurement.b.is_none() {
            self.measurement = Measurement::default();
            return;
        }
        // Con varios seleccionados, primero se vuelve a solo la base.
        if !self.also.is_empty() {
            self.also.clear();
            return;
        }
        self.tool = None;
    }

    /// Aplica la pose que entrega el gizmo al arrastrar el plano de corte. Si se está
    /// desplazando (no inclinando), se engancha a la marca de regla más cercana al punto
    /// donde el plano cruza cada regla.
    fn drag_cut_plane(&mut self, raw: Pose, tolerance: f32) {
        let start = *self.drag_start.get_or_insert(self.cut_pose);
        self.drag_raw = Some(raw);
        self.cut_pose = raw;
        self.snapped_marks.clear();
        if (raw.translation - start.translation).magnitude() < 1e-6 {
            return;
        }
        let normal = raw.rotation * vec3(0.0, 0.0, 1.0);
        if let Some((shift, mark)) = measure::plane_snap(&self.rulers, normal, raw.translation, tolerance) {
            self.cut_pose.translation += shift;
            self.snapped_marks.push(mark);
        }
    }

    /// Aplica la pose que entrega el gizmo al arrastrar con Mover, enganchando el objeto a
    /// las marcas de las reglas en los ejes en que se está moviendo. `tolerance` es la
    /// distancia de enganche en unidades del mundo.
    fn drag_to(&mut self, object: usize, raw: Pose, tolerance: f32) {
        let start = *self.drag_start.get_or_insert(self.objects[object].pose);
        self.drag_raw = Some(raw);
        self.objects[object].set_pose(raw);
        self.snapped_marks.clear();
        if self.rulers.is_empty() {
            return;
        }
        let moved = raw.translation - start.translation;
        let axes: Vec<Axis> = Axis::ALL.into_iter().filter(|a| moved.dot(a.unit()).abs() > 1e-6).collect();
        let obj = &self.objects[object];
        let (min, max) = obj.world_bbox;
        let features = obj.features();
        let mut points = vec![min, (min + max) * 0.5, max];
        points.extend(features.corners.iter().chain(&features.centers).map(|&p| raw.apply(p)));
        let snap = measure::ruler_snap(&self.rulers, &points, tolerance, &axes);
        if !snap.marks.is_empty() {
            let mut pose = raw;
            pose.translation += snap.offset;
            self.objects[object].set_pose(pose);
            self.snapped_marks = snap.marks;
        }
    }

    /// Punto con snap bajo el píxel dado: rasgos de los objetos visibles, la superficie bajo
    /// el cursor o el suelo.
    fn snap_at(&self, context: &Context, camera: &Camera, pixel: PhysicalPoint) -> Option<Snap> {
        let visible: Vec<&SceneObject> = self.objects.iter().filter(|o| o.visible).collect();
        let geometries = visible.iter().map(|o| &o.model.geometry);
        let surface = pick(context, camera, pixel, geometries, Cull::None).ok().flatten().map(|h| h.position);
        let targets: Vec<(&Features, Pose)> = visible.iter().map(|o| (o.features(), o.pose)).collect();
        snap::find_snap(camera, pixel, &targets, surface)
    }

    /// Recalcula las caras de "Apoyar en cara" si la herramienta está activa y el objeto
    /// seleccionado (o su pose) cambió desde el último cálculo.
    fn update_facets(&mut self) {
        let (Some(Tool::PlaceOnFace), Some(i)) = (self.tool, self.selected) else {
            self.facets = None;
            return;
        };
        let obj = &self.objects[i];
        if self.facets.as_ref().is_some_and(|c| c.object == i && c.pose == obj.pose) {
            return;
        }
        let facets = place_on_face::find_facets(&obj.world_mesh());
        let (min, max) = obj.world_bbox;
        let lift = (max - min).magnitude() * 2e-3;
        let overlays = facets.candidates.iter().map(|f| facet_overlay(&self.context, f, lift)).collect();
        self.facets = Some(FacetCache { object: i, pose: obj.pose, facets, overlays, hovered: None });
    }

    /// Rota el objeto (sobre su centro) para que la cara candidata `facet` mire hacia abajo
    /// (y, si está activado, alinea sus caras verticales con X/Y); luego lo baja o sube hasta
    /// que quede apoyado en z = 0.
    fn place_on_face(&mut self, facet: usize) {
        let Some(cache) = &self.facets else { return };
        let (object, facets) = (cache.object, &cache.facets);
        let rotation = place_on_face::placement_rotation(facets.candidates[facet].normal, &facets.planes, self.align_on_place);
        let obj = &mut self.objects[object];
        let mut pose = obj.pose;
        pose.rotation = (rotation * pose.rotation).normalize();
        obj.set_pose(pose);
        pose.translation.z -= obj.world_bbox.0.z;
        obj.set_pose(pose);
        self.status = match i18n::current() {
            Lang::Es => format!("{} apoyado en una cara", obj.name),
            Lang::En => format!("{} placed on a face", obj.name),
        };
    }

    /// Selecciona solo `object` (o nada).
    fn select_only(&mut self, object: Option<usize>) {
        self.selected = object;
        self.also.clear();
    }

    /// Agrega el objeto a la selección, o lo quita si ya estaba. Si se quita la base, el
    /// siguiente elegido pasa a serlo.
    fn toggle_selected(&mut self, object: usize) {
        if self.selected == Some(object) {
            self.selected = (!self.also.is_empty()).then(|| self.also.remove(0));
        } else if let Some(k) = self.also.iter().position(|&i| i == object) {
            self.also.remove(k);
        } else if self.selected.is_none() {
            self.selected = Some(object);
        } else {
            self.also.push(object);
        }
    }

    /// Objetos seleccionados, la base primero.
    fn selection(&self) -> Vec<usize> {
        self.selected.into_iter().chain(self.also.iter().copied()).collect()
    }

    /// Hace base a otro de los seleccionados (intercambia sus lugares).
    fn set_base(&mut self, object: usize) {
        if let (Some(k), Some(base)) = (self.also.iter().position(|&i| i == object), self.selected) {
            self.also[k] = base;
            self.selected = Some(object);
        }
    }

    /// Selecciona todos los visibles, conservando la base si lo es.
    fn select_all(&mut self) {
        let visible: Vec<usize> = (0..self.objects.len()).filter(|&i| self.objects[i].visible).collect();
        let base = self.selected.filter(|i| visible.contains(i)).or(visible.first().copied());
        self.selected = base;
        self.also = visible.into_iter().filter(|&i| Some(i) != base).collect();
    }

    /// Quita objetos de la escena y corrige los índices de la selección.
    fn delete_objects(&mut self, mut objects: Vec<usize>) {
        objects.retain(|&i| i < self.objects.len());
        objects.sort_unstable();
        objects.dedup();
        let mut names = Vec::new();
        for &removed in objects.iter().rev() {
            names.push(self.objects.remove(removed).name);
            let base = self.selected.and_then(|s| shift_after_remove(s, removed));
            self.also = self.also.iter().filter_map(|&i| shift_after_remove(i, removed)).collect();
            self.selected = match base {
                Some(s) => Some(s),
                None if self.selected.is_some() && !self.also.is_empty() => Some(self.also.remove(0)),
                None => None,
            };
        }
        self.status = match (names.as_slice(), i18n::current()) {
            ([name], Lang::Es) => format!("Eliminado {name}"),
            ([name], Lang::En) => format!("Deleted {name}"),
            (_, Lang::Es) => format!("Eliminados {} objetos", names.len()),
            (_, Lang::En) => format!("Deleted {} objects", names.len()),
        };
        self.renaming = None;
        self.array = None;
    }

    /// Operandos de una booleana sobre la selección (hacen falta dos o más).
    fn operands(&self) -> Option<Operands> {
        let ids = self.selection();
        (ids.len() >= 2).then(|| {
            Operands(ids.into_iter().map(|i| (i, Arc::as_ptr(&self.objects[i].mesh), self.objects[i].pose)).collect())
        })
    }

    /// Por qué no se puede combinar la selección, si hay un motivo.
    fn boolean_problem(&self) -> Option<String> {
        let open: Vec<&str> =
            self.selection().into_iter().filter(|&i| !self.objects[i].topology.is_closed()).map(|i| self.objects[i].name.as_str()).collect();
        (!open.is_empty()).then(|| {
            format!("{}: {}", tr("Hay mallas abiertas (repáralas primero)", "Some meshes are open (repair them first)"), open.join(", "))
        })
    }

    fn operand_meshes(&self, operands: &Operands) -> Vec<MeshData> {
        operands.0.iter().map(|&(i, ..)| self.objects[i].world_mesh()).collect()
    }

    /// Empieza a calcular de fondo la vista previa de `op`, si no está ya.
    fn request_preview(&mut self, op: BooleanOp) {
        let Some(operands) = self.operands() else { return };
        if self.boolean_problem().is_some() || self.previews.iter().any(|p| p.op == op && p.operands == operands) {
            return;
        }
        let meshes = self.operand_meshes(&operands);
        let (tx, rx) = mpsc::channel();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let result = csg::boolean_many(&meshes, op);
            let _ = tx.send((result, start.elapsed()));
            let _ = proxy.send_event(());
        });
        self.previews.push(BooleanPreview { op, operands, state: PreviewState::Computing(rx) });
    }

    /// Descarta las vistas previas de otra selección y recoge las que terminaron.
    fn update_previews(&mut self) {
        let operands = self.operands();
        self.previews.retain(|p| Some(&p.operands) == operands.as_ref());
        let color = self.selected.map(|i| self.objects[i].color).unwrap_or([200, 200, 200]);
        for preview in &mut self.previews {
            let PreviewState::Computing(rx) = &preview.state else { continue };
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => (Err(tr("falló la operación", "the operation failed").into()), Duration::ZERO),
            };
            let model = match &result.0 {
                Ok(Some(mesh)) => {
                    let material = PhysicalMaterial::new_opaque(
                        &self.context,
                        &CpuMaterial {
                            albedo: Srgba::new_opaque(color[0], color[1], color[2]),
                            roughness: 0.7,
                            metallic: 0.0,
                            ..Default::default()
                        },
                    );
                    Some(Box::new(Gm::new(Mesh::new(&self.context, &mesh.to_cpu_mesh()), material)))
                }
                _ => None,
            };
            preview.state = PreviewState::Done { result, model };
        }
    }

    fn preview(&self, op: BooleanOp) -> Option<&BooleanPreview> {
        self.previews.iter().find(|p| p.op == op)
    }

    /// Resultado listo de la booleana bajo el ratón, que se dibuja en lugar de los operandos:
    /// `Some(None)` si es vacío.
    fn shown_preview(&self, hover: Option<BooleanOp>) -> Option<Option<&Gm<Mesh, PhysicalMaterial>>> {
        match &self.preview(hover?)?.state {
            PreviewState::Done { result: (Ok(_), _), model } => Some(model.as_deref()),
            _ => None,
        }
    }

    /// Aplica `op` a la selección: los operandos se ocultan y el resultado, con el color
    /// de la base, queda seleccionado. Usa la vista previa si ya está calculada.
    fn apply_boolean(&mut self, op: BooleanOp) {
        let Some(operands) = self.operands() else { return };
        if let Some(problem) = self.boolean_problem() {
            self.status = problem;
            return;
        }
        let (result, time) = match self.previews.iter().position(|p| p.op == op && p.operands == operands) {
            Some(k) => match self.previews.swap_remove(k).state {
                PreviewState::Computing(rx) => rx
                    .recv()
                    .unwrap_or_else(|_| (Err(tr("falló la operación", "the operation failed").into()), Duration::ZERO)),
                PreviewState::Done { result, .. } => result,
            },
            None => {
                let meshes = self.operand_meshes(&operands);
                let start = Instant::now();
                (csg::boolean_many(&meshes, op), start.elapsed())
            }
        };
        match result {
            Ok(Some(mesh)) => {
                let ids: Vec<usize> = operands.0.iter().map(|&(i, ..)| i).collect();
                let names: Vec<&str> = ids.iter().map(|&i| self.objects[i].name.as_str()).collect();
                let name = combined_name(&names, op);
                let color = self.objects[ids[0]].color;
                let n = mesh.triangles.len();
                for &i in &ids {
                    self.objects[i].visible = false;
                }
                self.add_object(name, mesh);
                if let Some(obj) = self.objects.last_mut() {
                    obj.set_color(color);
                }
                self.status = match i18n::current() {
                    Lang::Es => format!("{} de {} objetos en {time:.0?} ({n} triángulos)", op.label(), ids.len()),
                    Lang::En => format!("{} of {} objects in {time:.0?} ({n} triangles)", op.label(), ids.len()),
                };
            }
            Ok(None) => self.status = format!("{}: {}", op.label(), tr("el resultado es vacío", "the result is empty")),
            Err(e) => self.status = e,
        }
    }

    fn apply_cut(&mut self, plane: CutPlane) {
        let obj = &self.objects[plane.object];
        let base = obj.name.clone();
        let start = Instant::now();
        match csg::split(&obj.world_mesh(), plane.normal, plane.offset) {
            Ok((positive, negative)) => {
                if positive.is_none() || negative.is_none() {
                    self.status = tr("El plano no atraviesa el objeto", "The plane does not cross the object").into();
                    return;
                }
                self.objects[plane.object].visible = false;
                for (half, sign) in [(positive, "+"), (negative, "−")] {
                    self.add_object(format!("{base} ({sign})"), half.unwrap());
                }
                self.status = format!("{} {:.0?}", tr("Corte en", "Cut in"), start.elapsed());
            }
            Err(e) => self.status = e,
        }
    }

    /// Recalcula el contorno de la vista previa si cambió el plano, el objeto o su pose.
    fn update_section_preview(&mut self, plane: Option<&CutPlane>) {
        let Some(plane) = plane else {
            self.section_preview = None;
            return;
        };
        let obj = &self.objects[plane.object];
        let key = (plane.object, Arc::as_ptr(&obj.mesh), obj.pose, self.cut_pose);
        if self.section_preview.as_ref().is_some_and(|p| p.key == key) {
            return;
        }
        let n = self.cut_pose.rotation * vec3(0.0, 0.0, 1.0);
        let loops = section::slice(&obj.world_mesh(), n, n.dot(self.cut_pose.translation));
        self.section_preview = Some(SectionPreview { key, loops });
    }

    /// Desplazamientos (a lo largo de la normal del plano de corte) de las secciones a
    /// exportar: la del plano, o todas las paralelas cada `section_step` sobre el objeto.
    fn section_offsets(&self, object: usize) -> Vec<f32> {
        let n = self.cut_pose.rotation * vec3(0.0, 0.0, 1.0);
        let current = n.dot(self.cut_pose.translation);
        if !self.section_multi {
            return vec![current];
        }
        let (lo, hi) = normal_range(self.objects[object].world_bbox, n);
        section::offsets(lo, hi, current, self.section_step)
    }

    /// Exporta el contorno del plano de corte (o las secciones paralelas) a SVG o DXF, en
    /// mm y en los ejes del plano, con la esquina de la caja de todas las secciones en (0, 0).
    /// Calcula las secciones a exportar y el nombre de archivo sugerido.
    fn prepare_section_export(&mut self) -> Option<(String, SectionExport)> {
        let plane = self.cut_plane()?;
        let obj = &self.objects[plane.object];
        let rotation = self.cut_pose.rotation;
        let (n, u, v) = (rotation * vec3(0.0, 0.0, 1.0), rotation * vec3(1.0, 0.0, 0.0), rotation * vec3(0.0, 1.0, 0.0));
        let mesh = obj.world_mesh();
        let default_name = format!("{}_{}.svg", obj.name.trim_end_matches(".stl"), tr("seccion", "section"));
        let sections: Vec<_> = self
            .section_offsets(plane.object)
            .into_iter()
            .map(|d| section::project(&section::slice(&mesh, n, d), u, v))
            .filter(|loops| !loops.is_empty())
            .collect();
        let Some((min, max)) = section::bounds(sections.iter().flatten()) else {
            self.status = tr("El plano no atraviesa el objeto", "The plane does not cross the object").into();
            return None;
        };
        Some((default_name, SectionExport { sections, min, max }))
    }

    /// Escribe las secciones en `path` (SVG o DXF según la extensión; SVG si no tiene).
    fn finish_section_export(&mut self, mut path: PathBuf, export: SectionExport) {
        let SectionExport { sections, min, max } = export;
        let dxf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dxf"));
        if !dxf && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
            path.as_mut_os_string().push(".svg");
        }
        // Varias secciones: una por archivo, numeradas, todas con el mismo origen.
        let paths: Vec<PathBuf> = if sections.len() == 1 {
            vec![path.clone()]
        } else {
            let (stem, ext) = (path.file_stem().unwrap_or_default().to_string_lossy(), if dxf { "dxf" } else { "svg" });
            let width = sections.len().to_string().len().max(2);
            (1..=sections.len()).map(|k| path.with_file_name(format!("{stem}_{k:0width$}.{ext}"))).collect()
        };
        for (loops, path) in sections.iter().zip(&paths) {
            let text = if dxf { section::to_dxf(loops, min) } else { section::to_svg(loops, min, max) };
            if let Err(e) = std::fs::write(path, text) {
                self.status = format!("{} {}: {e}", tr("Error al exportar", "Export failed"), path.display());
                return;
            }
        }
        self.status = match paths.len() {
            1 => format!("{} {}", tr("Exportado", "Exported"), path.display()),
            k => format!("{k} {} {}", tr("secciones exportadas en", "sections exported to"), path.parent().unwrap_or(Path::new("")).display()),
        };
    }

    fn snapshot(&self) -> SceneState {
        let objects = self
            .objects
            .iter()
            .map(|o| ObjectState {
                name: o.name.clone(),
                mesh: o.mesh.clone(),
                pose: o.pose,
                color: o.color,
                visible: o.visible,
                opacity: o.opacity,
                primitive: o.primitive.clone(),
            })
            .collect();
        SceneState { objects, selected: self.selected, also: self.also.clone() }
    }

    /// Vuelve a un estado del historial. Reutiliza la malla en GPU de los objetos cuya
    /// geometría no cambió; solo sube de nuevo las que ya no existen (p. ej. al deshacer
    /// un borrado).
    fn restore(&mut self, state: SceneState) {
        let mut old: Vec<Option<SceneObject>> = std::mem::take(&mut self.objects).into_iter().map(Some).collect();
        let mut objects = Vec::with_capacity(state.objects.len());
        for s in &state.objects {
            let reused = old.iter_mut().find(|o| o.as_ref().is_some_and(|o| Arc::ptr_eq(&o.mesh, &s.mesh))).and_then(Option::take);
            let mut obj = reused
                .unwrap_or_else(|| SceneObject::from_local(&self.context, s.name.clone(), s.mesh.clone(), s.pose, s.color));
            obj.name = s.name.clone();
            obj.set_color(s.color);
            obj.visible = s.visible;
            obj.set_opacity(s.opacity);
            obj.primitive = s.primitive.clone();
            obj.set_pose(s.pose);
            objects.push(obj);
        }
        self.objects = objects;
        let n = self.objects.len();
        self.selected = state.selected.filter(|&i| i < n);
        self.also = state.also.iter().copied().filter(|&i| i < n && Some(i) != self.selected).collect();
        self.facets = None;
        self.renaming = None;
        self.array = None;
        self.committed = state;
    }

    /// La escena actual para guardarla como proyecto.
    fn to_project(&self) -> Project {
        let state = self.snapshot();
        let objects = state
            .objects
            .into_iter()
            .map(|o| project::ObjectData {
                name: o.name,
                mesh: o.mesh,
                pose: o.pose,
                color: o.color,
                visible: o.visible,
                opacity: o.opacity,
                primitive: o.primitive,
            })
            .collect();
        Project {
            objects,
            rulers: self.rulers.clone(),
            primitive_count: self.primitive_count,
            selected: state.selected,
            also: state.also,
        }
    }

    /// Reemplaza la escena por la del proyecto. Se puede deshacer: la escena anterior queda
    /// en el historial.
    fn open_project(&mut self, path: &Path) {
        let project = match project::load(path) {
            Ok(project) => project,
            Err(e) => {
                self.status = format!("{} {}: {e}", tr("Error en", "Error in"), path.display());
                return;
            }
        };
        self.commit_changes();
        self.history.record(self.committed.clone());
        let objects = project
            .objects
            .into_iter()
            .map(|o| ObjectState {
                name: o.name,
                mesh: o.mesh,
                pose: o.pose,
                color: o.color,
                visible: o.visible,
                opacity: o.opacity,
                primitive: o.primitive,
            })
            .collect();
        self.tool = None;
        self.previews.clear();
        self.measurement = Measurement::default();
        self.ruler_start = None;
        self.restore(SceneState { objects, selected: project.selected, also: project.also });
        self.rulers = project.rulers;
        self.primitive_count = project.primitive_count;
        self.saved = self.committed.clone();
        self.project_path = Some(path.to_path_buf());
        self.status = format!("{} {}", tr("Proyecto abierto:", "Project opened:"), path.display());
    }

    fn save_project(&mut self, path: &Path, project: &Project, state: SceneState) {
        match project::save(path, project) {
            Ok(()) => {
                self.saved = state;
                self.project_path = Some(path.to_path_buf());
                self.status = format!("{} {}", tr("Proyecto guardado:", "Project saved:"), path.display());
            }
            Err(e) => self.status = format!("{}: {e}", tr("Error al guardar", "Save failed")),
        }
    }

    /// Hay cambios en los objetos desde que se guardó o abrió el proyecto.
    fn unsaved(&self) -> bool {
        !self.committed.same_scene(&self.saved)
    }

    fn undo(&mut self) {
        match self.history.undo(self.snapshot()) {
            Some(previous) => {
                self.restore(previous);
                self.status = tr("Deshecho", "Undone").into();
            }
            None => self.status = tr("Nada que deshacer", "Nothing to undo").into(),
        }
    }

    fn redo(&mut self) {
        match self.history.redo(self.snapshot()) {
            Some(next) => {
                self.restore(next);
                self.status = tr("Rehecho", "Redone").into();
            }
            None => self.status = tr("Nada que rehacer", "Nothing to redo").into(),
        }
    }

    /// Si la escena cambió desde el último estado confirmado, guarda ese estado en el
    /// historial. Se llama al final de cada cuadro sin botones del ratón presionados, así
    /// que un arrastre completo queda como un solo paso.
    fn commit_changes(&mut self) {
        if self.renaming.is_some() {
            return;
        }
        let current = self.snapshot();
        if current.same_scene(&self.committed) {
            self.committed.selected = current.selected;
            self.committed.also = current.also;
        } else {
            let previous = std::mem::replace(&mut self.committed, current);
            self.history.record(previous);
        }
    }

    /// Repara la malla del objeto (ver `repair.rs`) conservando su pose.
    fn repair_object(&mut self, object: usize) {
        let obj = &mut self.objects[object];
        let (fixed, report) = repair::repair(&obj.mesh);
        if !report.changed_anything() {
            self.status = format!("{}: {}", obj.name, tr("no se encontró nada que reparar", "nothing to repair"));
            return;
        }
        obj.set_local_mesh(&self.context, fixed);
        obj.primitive = None;
        let mut parts = Vec::new();
        for (count, what) in [
            (report.welded_vertices, tr("vértices soldados", "vertices welded")),
            (report.removed_triangles, tr("triángulos eliminados", "triangles removed")),
            (report.flipped_triangles, tr("caras invertidas", "faces flipped")),
            (report.holes_filled, tr("agujeros cerrados", "holes filled")),
            (report.merged_parts, tr("piezas fusionadas", "parts merged")),
        ] {
            if count > 0 {
                parts.push(format!("{what}: {count}"));
            }
        }
        let (name, parts) = (&obj.name, parts.join(", "));
        let (boundary, bad) = (report.topology.boundary_edges, report.topology.bad_edges);
        self.status = match (report.topology.is_closed(), i18n::current()) {
            (true, Lang::Es) => format!("{name} reparado: {parts}"),
            (true, Lang::En) => format!("{name} repaired: {parts}"),
            (false, Lang::Es) => {
                format!("{name} reparado en parte ({parts}); quedan {boundary} bordes y {bad} aristas con más de dos caras")
            }
            (false, Lang::En) => {
                format!("{name} partially repaired ({parts}); {boundary} boundary edges and {bad} edges with more than two faces remain")
            }
        };
        self.facets = None;
    }

    /// Caja envolvente de los objetos visibles.
    fn bounding_box(&self) -> Option<(Vec3, Vec3)> {
        self.objects
            .iter()
            .filter(|o| o.visible)
            .map(|o| o.world_bbox)
            .reduce(|(amin, amax), (bmin, bmax)| {
                (
                    vec3(amin.x.min(bmin.x), amin.y.min(bmin.y), amin.z.min(bmin.z)),
                    vec3(amax.x.max(bmax.x), amax.y.max(bmax.y), amax.z.max(bmax.z)),
                )
            })
    }
}

/// Acciones pedidas desde la UI; se ejecutan fuera del closure de egui.
#[derive(Default)]
struct UiActions {
    open: bool,
    /// Abrir el diálogo para importar SVG extruidos.
    import_svg: bool,
    fit: bool,
    undo: bool,
    redo: bool,
    delete: Option<usize>,
    export: Option<usize>,
    pose: Option<(usize, Pose)>,
    /// Booleana a aplicar a la selección.
    boolean: Option<BooleanOp>,
    /// Botón de booleana bajo el ratón: su resultado se muestra en el visor.
    boolean_hover: Option<BooleanOp>,
    /// Supr: eliminar todos los seleccionados.
    delete_selection: bool,
    cut: bool,
    export_section: bool,
    add_primitive: Option<Primitive>,
    clone: Option<usize>,
    resize: Option<(usize, Primitive)>,
    /// Elegir un archivo de fuente para el texto con este índice.
    load_font: Option<usize>,
    repair: Option<usize>,
    scale: Option<(usize, Vec3)>,
    create_array: bool,
    save_project: bool,
    /// Guardar el proyecto eligiendo siempre el archivo.
    save_project_as: bool,
}

fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(project::EXTENSION))
}

fn main() {
    i18n::set(i18n::detect());
    // Buscar las fuentes del sistema puede tardar; se hace de fondo para que el primer texto
    // no detenga la ventana.
    std::thread::spawn(text::families);
    // La ventana se crea con winit directamente: `WindowSettings` de three-d no permite
    // ponerle ícono.
    let event_loop = winit::event_loop::EventLoop::new();
    let winit_window = winit::window::WindowBuilder::new()
        .with_title("simpleSTL")
        .with_min_inner_size(winit::dpi::LogicalSize::new(640.0, 480.0))
        .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 800.0))
        .with_window_icon(window_icon())
        .build(&event_loop)
        .unwrap();
    winit_window.focus_window();
    let mut dialogs = dialog::Dialogs::new(event_loop.create_proxy());
    let proxy = event_loop.create_proxy();
    let window = Window::from_winit_window(winit_window, event_loop, SurfaceSettings::default(), false).unwrap();
    let context = window.gl();

    let mut control = CameraController::new(vec3(0.0, 0.0, 0.0));
    let mut camera = control.new_camera(window.viewport());
    let mut gui = GUI::new(&context);
    theme::install(gui.context());
    let logo = icon_rgba().map(|(rgba, width, height)| {
        let image = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        gui.context().load_texture("logo", image, egui::TextureOptions::LINEAR)
    });

    let ambient = AmbientLight::new(&context, 0.35, Srgba::WHITE);
    let key = DirectionalLight::new(&context, 2.0, Srgba::WHITE, vec3(-1.0, 1.0, -2.0));
    let fill = DirectionalLight::new(&context, 0.8, Srgba::WHITE, vec3(1.0, -0.5, 1.0));
    let mut axes = Axes::new(&context, 0.01, 1.0);
    let mut ground = Ground::new(&context, vec3(0.0, 0.0, 0.0), 100.0);
    let mut cut_preview = Gm::new(
        Mesh::new(&context, &CpuMesh::square()),
        ColorMaterial::new_transparent(
            &context,
            &CpuMaterial { albedo: Srgba::new(255, 200, 60, 80), ..Default::default() },
        ),
    );

    let mut app = App {
        context: context.clone(),
        objects: Vec::new(),
        selected: None,
        also: Vec::new(),
        status: String::new(),
        previews: Vec::new(),
        proxy,
        tool: None,
        cut_pose: Pose::at(vec3(0.0, 0.0, 0.0)),
        facets: None,
        primitive_count: 0,
        align_on_place: true,
        history: History::new(100),
        committed: SceneState { objects: Vec::new(), selected: None, also: Vec::new() },
        grid_spacing: ground.spacing,
        renaming: None,
        rename_needs_focus: false,
        measurement: Measurement::default(),
        axis_lock: None,
        rulers: Vec::new(),
        ruler_start: None,
        ruler_spacing: 10.0,
        ruler_marks: true,
        ruler_divisions: 2,
        ruler_split: false,
        hover_snap: None,
        drag_start: None,
        drag_raw: None,
        snapped_marks: Vec::new(),
        scale_locked: true,
        array: None,
        section_multi: false,
        section_step: 3.0,
        section_preview: None,
        project_path: None,
        saved: SceneState { objects: Vec::new(), selected: None, also: Vec::new() },
    };
    for arg in open_order(std::env::args_os().skip(1).map(PathBuf::from).collect()) {
        app.load(&arg);
    }
    // Los archivos abiertos al iniciar son el punto de partida, no un paso para deshacer.
    app.committed = app.snapshot();
    app.history = History::new(100);
    if app.project_path.is_some() {
        app.saved = app.committed.clone();
    }
    let mut needs_fit = !app.objects.is_empty();
    // egui necesita un par de cuadros extra para asentar su layout tras cada evento.
    let mut extra_frames: u32 = 3;
    let mut manipulator = Manipulator::new();
    let mut panel_width = 0.0f32;
    let mut top_height = 0.0f32;

    window.render_loop(move |mut frame_input| {
        if !frame_input.events.is_empty() {
            extra_frames = 3;
        }
        let mut actions = UiActions::default();
        app.update_previews();
        let window_viewport = frame_input.viewport;
        let dpr = frame_input.device_pixel_ratio;

        // El visor 3D ocupa lo que dejan libre la barra superior y el panel lateral (medidas
        // del cuadro anterior). En three-d el origen está abajo, así que la barra solo le
        // quita alto.
        let panel_px = (panel_width * dpr) as u32;
        let top_px = (top_height * dpr) as u32;
        let viewport = Viewport {
            x: panel_px as i32,
            y: 0,
            width: window_viewport.width.saturating_sub(panel_px).max(1),
            height: window_viewport.height.saturating_sub(top_px).max(1),
        };
        camera.set_viewport(viewport);

        manipulator.track_input(&frame_input.events, dpr, window_viewport.height);
        let mut dragged_pose = None;
        let mut cube_action = None;
        // Zonas del visor tapadas por controles: ahí los clics no seleccionan en la escena.
        let mut blocked: Vec<egui::Rect> = Vec::new();
        let mut orthographic = control.is_orthographic();
        let (tool_before, selected_before) = (app.tool, app.selected);
        let mut pointer_over_ui = false;

        gui.update(
            &mut frame_input.events,
            frame_input.accumulated_time,
            window_viewport,
            dpr,
            |ui| {
                top_height = egui::Panel::top("top_bar")
                    .exact_size(44.0)
                    .show_inside(ui, |ui| top_bar(ui, &mut app, logo.as_ref(), &mut actions))
                    .response
                    .rect
                    .height();
                panel_width = egui::Panel::left("panel")
                    // Ancho fijo: si se ajusta al contenido, el visor cambia de tamaño entre cuadros.
                    .exact_size(300.0)
                    .show_inside(ui, |ui| side_panel(ui, &mut app, &mut actions))
                    .response
                    .rect
                    .width();
                let view_rect = egui::Rect::from_min_max(
                    egui::pos2(panel_width, top_height),
                    egui::pos2(window_viewport.width as f32 / dpr, window_viewport.height as f32 / dpr),
                );
                let cube_rect = viewcube::rect(view_rect);
                cube_action = viewcube::show(ui.ctx(), cube_rect, &camera);
                blocked.push(cube_rect);
                blocked.push(viewcube::projection_button(ui.ctx(), cube_rect, &mut orthographic));
                draw_overlays(ui.ctx(), &camera, view_rect, dpr, window_viewport.height, &app);
                dragged_pose = manipulator.update(ui.ctx(), &camera, view_rect, &blocked, gizmo_target(&app));
                // Menús y listas desplegables pueden quedar sobre el visor: un clic en ellos no
                // debe llegar a la escena (deseleccionaría el objeto).
                pointer_over_ui = ui.ctx().is_pointer_over_egui();
            },
        );

        // Animaciones de egui (menús, tooltips, cursor de texto): seguir dibujando mientras las pida.
        // (2 y no 1: al final del cuadro se descuenta uno.)
        if gui.context().requested_repaint_last_pass() || gui.context().has_requested_repaint() {
            extra_frames = extra_frames.max(2);
        }
        if let (Some(pose), Some(i)) = (dragged_pose, app.selected) {
            match app.tool {
                // Enganche a las reglas: 10 puntos de pantalla, en unidades del mundo.
                Some(Tool::Cut) => app.drag_cut_plane(pose, 10.0 * dpr * world_per_pixel(&camera, pose.translation)),
                Some(Tool::Move) => app.drag_to(i, pose, 10.0 * dpr * world_per_pixel(&camera, pose.translation)),
                Some(Tool::Scale) => app.drag_scale(i, pose),
                _ => app.objects[i].set_pose(pose),
            }
        }
        if orthographic != control.is_orthographic() {
            control.set_orthographic(&mut camera, orthographic);
        }
        // Atajos de teclado (egui ya marcó como manejadas las teclas si hay un campo de texto activo).
        let has_selection = app.selected.is_some();
        let measuring = matches!(app.tool, Some(Tool::Measure | Tool::Ruler));
        for event in frame_input.events.iter_mut() {
            let Event::KeyPress { kind, modifiers, handled } = event else { continue };
            if *handled || modifiers.alt {
                continue;
            }
            *handled = true;
            match (*kind, modifiers.ctrl) {
                (Key::Z, true) if modifiers.shift => app.redo(),
                (Key::Z, true) => app.undo(),
                (Key::Y, true) => app.redo(),
                (Key::S, true) if modifiers.shift => actions.save_project_as = true,
                (Key::S, true) => actions.save_project = true,
                (Key::O, true) => actions.open = true,
                (Key::D, true) if has_selection => actions.clone = app.selected,
                (Key::O, false) => control.set_orthographic(&mut camera, !control.is_orthographic()),
                (Key::A, true) => app.select_all(),
                (Key::Escape, false) if app.tool.is_some() || !app.also.is_empty() => app.escape(),
                (Key::Delete, false) if has_selection => actions.delete_selection = true,
                // Con Medir o Regla, X/Y/Z fijan el eje (o lo liberan si ya estaba fijado).
                (key @ (Key::X | Key::Y | Key::Z), false) if measuring => {
                    let axis = match key {
                        Key::X => Axis::X,
                        Key::Y => Axis::Y,
                        _ => Axis::Z,
                    };
                    app.axis_lock = if app.axis_lock == Some(axis) { None } else { Some(axis) };
                }
                (key, false) => match Tool::ALL.into_iter().find(|t| t.key() == key) {
                    Some(tool) if has_selection || !tool.needs_object() => {
                        app.tool = if app.tool == Some(tool) { None } else { Some(tool) };
                    }
                    _ => *handled = false,
                },
                _ => *handled = false,
            }
        }
        if actions.undo {
            app.undo();
        }
        if actions.redo {
            app.redo();
        }
        if let Some((i, pose)) = actions.pose {
            app.objects[i].set_pose(pose);
        }
        if let Some((i, scale)) = actions.scale {
            app.set_scale(i, scale);
        }
        match cube_action {
            Some(viewcube::Action::LookFrom(direction)) => control.look_from(direction),
            Some(viewcube::Action::Orbit(delta)) => control.orbit_by_drag(&mut camera, delta),
            None => {}
        }
        // Posición física (three-d) en el visor libre de controles, si corresponde.
        let in_scene = |p: PhysicalPoint| {
            let point = egui::pos2(p.x / dpr, (window_viewport.height as f32 - p.y) / dpr);
            !pointer_over_ui && p.x >= viewport.x as f32 && p.y < viewport.height as f32 && !blocked.iter().any(|r| r.contains(point))
        };

        app.update_facets();
        // Resaltar la cara bajo el cursor.
        let last_motion = frame_input.events.iter().rev().find_map(|e| match e {
            Event::MouseMotion { position, .. } => Some(*position),
            _ => None,
        });
        if let (Some(cache), Some(p)) = (app.facets.as_mut(), last_motion) {
            let hovered = if in_scene(p) { pick_facet(&context, &camera, cache, p) } else { None };
            if hovered != cache.hovered {
                for (k, overlay) in cache.overlays.iter_mut().enumerate() {
                    overlay.material.color = if Some(k) == hovered { FACET_HOVER_COLOR } else { FACET_COLOR };
                }
                cache.hovered = hovered;
            }
        }

        // Punto con snap bajo el cursor, para Medir y Regla.
        if measuring {
            if let Some(p) = last_motion {
                app.hover_snap = if in_scene(p) { app.snap_at(&context, &camera, p) } else { None };
            }
        }

        if let Some(click) = manipulator.consume_events(&mut frame_input.events) {
            let p = click.position;
            if in_scene(p) && measuring {
                if let Some(snap) = app.snap_at(&context, &camera, p) {
                    app.measure_click(snap.position);
                }
            } else if in_scene(p) {
                // Con "Apoyar en cara", un clic sobre una cara resaltada tiene prioridad.
                let facet = app.facets.as_ref().and_then(|c| pick_facet(&context, &camera, c, p));
                if let Some(facet) = facet {
                    app.place_on_face(facet);
                } else {
                    // Selección con el ratón: el índice de geometría es la posición en `visible`.
                    let visible: Vec<usize> = (0..app.objects.len()).filter(|&i| app.objects[i].visible).collect();
                    let geometries = visible.iter().map(|&i| &app.objects[i].model.geometry);
                    if let Ok(hit) = pick(&context, &camera, click.position, geometries, Cull::None) {
                        // Ctrl/Shift, o la herramienta Booleana, agregan o quitan de la selección.
                        let extend = click.extend || app.tool == Some(Tool::Boolean);
                        match hit.map(|h| visible[h.geometry_id as usize]) {
                            Some(i) if extend => app.toggle_selected(i),
                            Some(i) => app.select_only(Some(i)),
                            None if extend => {}
                            None => app.select_only(None),
                        }
                    }
                }
            }
        }

        if actions.open {
            dialogs.open(FileAction::Open, || {
                rfd::FileDialog::new()
                    .set_title(tr("Abrir proyecto, STL o SVG", "Open project, STL or SVG"))
                    .add_filter(tr("Proyecto, STL o SVG", "Project, STL or SVG"), &["sstl", "SSTL", "stl", "STL", "svg", "SVG"])
                    .add_filter(tr("Proyecto simpleSTL", "simpleSTL project"), &["sstl", "SSTL"])
                    .add_filter("STL", &["stl", "STL"])
                    .add_filter(tr("SVG (se extruye)", "SVG (extruded)"), &["svg", "SVG"])
                    .pick_files()
                    .unwrap_or_default()
            });
        }
        if let Some(i) = actions.delete {
            app.delete_objects(vec![i]);
        } else if actions.delete_selection {
            app.delete_objects(app.selection());
        }
        if let Some(obj) = actions.export.and_then(|i| app.objects.get(i)).filter(|_| !dialogs.is_open()) {
            let default_name = format!("{}.stl", obj.name.trim_end_matches(".stl"));
            dialogs.open(FileAction::ExportStl(obj.world_mesh()), move || {
                rfd::FileDialog::new()
                    .set_title(tr("Exportar STL", "Export STL"))
                    .add_filter("STL", &["stl"])
                    .set_file_name(default_name)
                    .save_file()
                    .into_iter()
                    .collect()
            });
        }
        if (actions.save_project || actions.save_project_as) && !dialogs.is_open() {
            app.commit_changes();
            let (project, state) = (app.to_project(), app.committed.clone());
            match app.project_path.clone().filter(|_| !actions.save_project_as) {
                Some(path) => app.save_project(&path, &project, state),
                None => {
                    let default_name = app
                        .project_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map_or(format!("{}.sstl", tr("proyecto", "project")), |n| n.to_string_lossy().into_owned());
                    dialogs.open(FileAction::SaveProject(project, state), move || {
                        rfd::FileDialog::new()
                            .set_title(tr("Guardar proyecto", "Save project"))
                            .add_filter(tr("Proyecto simpleSTL", "simpleSTL project"), &["sstl"])
                            .set_file_name(default_name)
                            .save_file()
                            .into_iter()
                            .collect()
                    });
                }
            }
        }
        if let Some(primitive) = actions.add_primitive {
            app.add_primitive(primitive);
        }
        if let Some(i) = actions.clone {
            app.clone_object(i);
        }
        if let Some((i, primitive)) = actions.resize {
            app.resize_primitive(i, primitive);
        }
        if let Some(i) = actions.load_font.filter(|_| !dialogs.is_open()) {
            dialogs.open(FileAction::LoadFont(i), || {
                rfd::FileDialog::new()
                    .set_title(tr("Cargar fuente", "Load font"))
                    .add_filter(tr("Fuentes", "Fonts"), &["ttf", "otf", "ttc", "otc", "TTF", "OTF", "TTC"])
                    .pick_file()
                    .into_iter()
                    .collect()
            });
        }
        if actions.import_svg && !dialogs.is_open() {
            dialogs.open(FileAction::ImportSvg, || {
                rfd::FileDialog::new()
                    .set_title(tr("Importar SVG", "Import SVG"))
                    .add_filter("SVG", &["svg", "SVG"])
                    .pick_files()
                    .unwrap_or_default()
            });
        }
        if let Some(i) = actions.repair {
            app.repair_object(i);
        }
        if actions.create_array {
            app.create_array();
        }
        if let Some(op) = actions.boolean {
            app.apply_boolean(op);
        } else if let Some(op) = actions.boolean_hover {
            app.request_preview(op);
        }
        if actions.cut {
            if let Some(plane) = app.cut_plane() {
                app.apply_cut(plane);
            }
        }
        if actions.export_section
            && !dialogs.is_open()
            && let Some((default_name, export)) = app.prepare_section_export()
        {
            dialogs.open(FileAction::ExportSection(export), move || {
                rfd::FileDialog::new()
                    .set_title(tr("Exportar sección", "Export section"))
                    .add_filter("SVG", &["svg"])
                    .add_filter("DXF", &["dxf"])
                    .set_file_name(default_name)
                    .save_file()
                    .into_iter()
                    .collect()
            });
        }
        if let Some((action, paths)) = dialogs.poll() {
            extra_frames = extra_frames.max(2);
            match action {
                FileAction::Open => {
                    let before = app.objects.len();
                    let opens_project = paths.iter().any(|p| is_project(p));
                    for path in &open_order(paths) {
                        app.load(path);
                    }
                    needs_fit |= (before == 0 || opens_project) && !app.objects.is_empty();
                }
                FileAction::SaveProject(project, state) => {
                    if let Some(mut path) = paths.into_iter().next() {
                        if !is_project(&path) {
                            path.as_mut_os_string().push(".sstl");
                        }
                        app.save_project(&path, &project, state);
                    }
                }
                FileAction::ExportStl(mesh) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.status = match mesh.save_stl(&path) {
                            Ok(()) => format!("{} {}", tr("Exportado", "Exported"), path.display()),
                            Err(e) => format!("{}: {e}", tr("Error al exportar", "Export failed")),
                        };
                    }
                }
                FileAction::ExportSection(export) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.finish_section_export(path, export);
                    }
                }
                FileAction::LoadFont(i) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.load_font(i, &path);
                    }
                }
                FileAction::ImportSvg => {
                    let before = app.objects.len();
                    for path in &paths {
                        app.import_svg(path);
                    }
                    needs_fit |= before == 0 && !app.objects.is_empty();
                }
            }
        }
        if app.tool != tool_before || app.selected != selected_before {
            app.on_tool_or_selection_changed();
        }
        let cut_plane = app.cut_plane();
        app.update_section_preview(cut_plane.as_ref());

        // El encuadre inicial espera a que el panel tenga su ancho real (no existe en el primer cuadro).
        if actions.fit || (needs_fit && viewport.x > 0) {
            if let Some((min, max)) = app.bounding_box() {
                control.fit(&mut camera, min, max);
                let size = (max - min).magnitude();
                axes = Axes::new(&context, size * 0.004, size * 0.3);
                ground = Ground::new(&context, (min + max) * 0.5, (max.x - min.x).max(max.y - min.y) * 1.6);
                app.grid_spacing = ground.spacing;
            }
            needs_fit = false;
        }
        // La rueda sobre un menú o lista desplegable que tapa el visor (p. ej. el selector de
        // fuentes) desplaza la lista; three-d no siempre la marca como manejada.
        if pointer_over_ui {
            for event in frame_input.events.iter_mut() {
                if let Event::MouseWheel { handled, .. } = event {
                    *handled = true;
                }
            }
        }
        control.handle_events(&mut camera, &mut frame_input.events);
        if control.animate(&mut camera, frame_input.accumulated_time) {
            extra_frames = extra_frames.max(2);
        }

        // Confirmar cambios en el historial cuando no hay un arrastre en curso.
        if !gui.context().input(|i| i.pointer.any_down()) {
            app.settle_scale();
            app.commit_changes();
            app.drag_start = None;
            app.drag_raw = None;
            app.snapped_marks.clear();
        }

        // Pasando el ratón por un botón de booleana con el resultado listo, este se dibuja en
        // lugar de los operandos (nada, si es vacío).
        let selection = app.selection();
        let previewing = app.shown_preview(actions.boolean_hover).is_some();
        for (i, obj) in app.objects.iter_mut().enumerate() {
            obj.set_highlight(!previewing && selection.contains(&i));
        }
        let shown = app.shown_preview(actions.boolean_hover);
        let mut scene: Vec<&dyn Object> = (0..app.objects.len())
            .filter(|&i| app.objects[i].visible && !(shown.is_some() && selection.contains(&i)))
            .map(|i| &app.objects[i].model as &dyn Object)
            .collect();
        if let Some(Some(model)) = shown {
            scene.push(model);
        }
        scene.push(&axes);
        scene.extend(ground.objects());
        if let Some(cache) = &app.facets {
            scene.extend(cache.overlays.iter().map(|o| o as &dyn Object));
        }
        if let Some(plane) = &cut_plane {
            cut_preview.set_transformation(plane.transform);
            scene.push(&cut_preview);
        }

        frame_input
            .screen()
            .clear(ClearState::color_and_depth(0.16, 0.17, 0.19, 1.0, 1.0))
            .render(&camera, scene, &[&ambient, &key, &fill])
            .write(|| gui.render())
            .unwrap();

        extra_frames = extra_frames.saturating_sub(1);
        FrameOutput { wait_next_event: extra_frames == 0, ..Default::default() }
    });
}

/// Ícono de la ventana (barra de título y de tareas). Wayland no lo usa: allí el escritorio
/// toma el del archivo .desktop.
fn window_icon() -> Option<winit::window::Icon> {
    let (rgba, width, height) = icon_rgba()?;
    winit::window::Icon::from_rgba(rgba, width, height).ok()
}

/// Píxeles RGBA del ícono de 64 px (ventana y logo de la barra superior).
fn icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let decoder = png::Decoder::new(&include_bytes!("../packaging/simplestl-64.png")[..]);
    let mut reader = decoder.read_info().ok()?;
    let mut rgba = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut rgba).ok()?;
    if frame.color_type != png::ColorType::Rgba || frame.bit_depth != png::BitDepth::Eight {
        return None; // scripts/build-icons.sh lo genera como RGBA de 8 bits
    }
    rgba.truncate(frame.buffer_size());
    Some((rgba, frame.width, frame.height))
}

/// Separa el sufijo de copia " (N)" de un nombre: ("pieza", Some(2)) para "pieza (2)".
/// Es igual en todos los idiomas, para que la numeración no dependa del idioma activo.
/// Orden para abrir varios archivos: los proyectos primero (cada uno reemplaza la escena),
/// así los STL y SVG elegidos junto con uno se le agregan en vez de perderse.
fn open_order(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort_by_key(|p| !is_project(p));
    paths
}

fn split_copy_suffix(name: &str) -> (&str, Option<u32>) {
    if let Some((base, rest)) = name.rsplit_once(" (") {
        if let Some(Ok(n)) = rest.strip_suffix(')').map(str::parse::<u32>) {
            return (base, Some(n));
        }
    }
    (name, None)
}

/// Nombre para una copia de `name`: "base (N)", con N uno más que la mayor copia existente
/// de la misma base. Copiar una copia no acumula sufijos.
fn copy_name<'a>(name: &str, existing: impl Iterator<Item = &'a str>) -> String {
    let (base, _) = split_copy_suffix(name);
    let last = existing
        .filter_map(|other| match split_copy_suffix(other) {
            (b, Some(n)) if b == base => Some(n),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    format!("{base} ({})", last + 1)
}

/// Qué manipula el gizmo según la herramienta activa: el objeto, el plano de corte o nada.
fn gizmo_target(app: &App) -> Option<(Pose, GizmoSetup)> {
    let obj = app.selected.and_then(|i| app.objects.get(i)).filter(|o| o.visible)?;
    match app.tool? {
        Tool::Move => Some((app.drag_raw.unwrap_or(obj.pose), GizmoSetup::translate())),
        Tool::Rotate => Some((obj.pose, GizmoSetup::rotate())),
        Tool::Scale => Some((app.drag_raw.unwrap_or(obj.pose), GizmoSetup::scale())),
        Tool::Cut => Some((app.drag_raw.unwrap_or(app.cut_pose), GizmoSetup::cut_plane())),
        Tool::Boolean | Tool::PlaceOnFace | Tool::Measure | Tool::Ruler => None,
    }
}

/// Unidades del mundo por píxel físico cerca de `p`.
fn world_per_pixel(camera: &Camera, p: Vec3) -> f32 {
    let (a, b) = (camera.pixel_at_position(p), camera.pixel_at_position(p + camera.right_direction()));
    1.0 / vec2(b.x - a.x, b.y - a.y).magnitude().max(1e-6)
}

/// Reglas, la medición en curso y el marcador de snap, dibujados sobre el visor.
fn draw_overlays(ctx: &egui::Context, camera: &Camera, view: egui::Rect, dpr: f32, window_height: u32, app: &App) {
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("overlays"))).with_clip_rect(view);
    let project = |p: Vec3| {
        if (p - camera.position()).dot(camera.view_direction()) <= camera.z_near() {
            return None; // detrás de la cámara
        }
        let px = camera.pixel_at_position(p);
        Some(egui::pos2(px.x / dpr, (window_height as f32 - px.y) / dpr))
    };
    for ruler in &app.rulers {
        measure::draw_ruler(&painter, &project, ruler, &app.snapped_marks);
    }
    // Vista previa de "Clonar en matriz": la caja de cada copia.
    if let Some((params, obj)) = app.array.and_then(|a| app.objects.get(a.object).map(|o| (a, o))) {
        let (min, max) = obj.world_bbox;
        let stroke = egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(255, 200, 60));
        for offset in array_offsets(params.columns, params.rows, max - min, params.gap_x, params.gap_y) {
            let corner = |k: usize| {
                let pick = |bit: usize, lo: f32, hi: f32| if k & bit == 0 { lo } else { hi };
                vec3(pick(1, min.x, max.x), pick(2, min.y, max.y), pick(4, min.z, max.z)) + offset
            };
            // Aristas de la caja: pares de esquinas que difieren en un solo eje.
            for (a, b) in (0..8).flat_map(|a| [1, 2, 4].map(|bit| (a, a | bit))).filter(|(a, b)| a != b) {
                if let (Some(pa), Some(pb)) = (project(corner(a)), project(corner(b))) {
                    painter.line_segment([pa, pb], stroke);
                }
            }
        }
    }
    // Contorno de la sección en el plano de corte.
    if let Some(preview) = &app.section_preview {
        let stroke = egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(255, 220, 60));
        for line in &preview.loops {
            let n = line.points.len();
            let segments = if line.closed { n } else { n.saturating_sub(1) };
            for k in 0..segments {
                if let (Some(a), Some(b)) = (project(line.points[k]), project(line.points[(k + 1) % n])) {
                    painter.line_segment([a, b], stroke);
                }
            }
        }
    }
    let hover = app.hover_snap.map(|s| s.position);
    match app.tool {
        Some(Tool::Measure) => {
            if let Some(a) = app.measurement.a {
                if let Some(b) = app.measurement.b.or(hover) {
                    measure::draw_measurement(&painter, &project, a, b, measure::axis_between(a, b, app.axis_lock));
                }
            }
        }
        Some(Tool::Ruler) => {
            if let (Some(start), Some(end)) = (app.ruler_start, hover) {
                let axis = measure::axis_between(start, end, app.axis_lock);
                if let Some(preview) = Ruler::between(start, end, axis, app.new_ruler_spacing(), app.new_ruler_divisions()) {
                    measure::draw_ruler(&painter, &project, &preview, &[]);
                }
            }
        }
        _ => return,
    }
    for point in [app.measurement.a, app.ruler_start].into_iter().flatten() {
        if let Some(p) = project(point) {
            painter.circle_filled(p, 4.0, egui::Color32::WHITE);
        }
    }
    if let Some(snap) = app.hover_snap {
        if let Some(p) = project(snap.position) {
            measure::draw_snap(&painter, p, snap.kind);
        }
    }
}

/// Índice de la cara de "Apoyar en cara" bajo el píxel dado, si hay alguna.
fn pick_facet(context: &Context, camera: &Camera, cache: &FacetCache, pixel: PhysicalPoint) -> Option<usize> {
    let geometries = cache.overlays.iter().map(|o| &o.geometry);
    pick(context, camera, pixel, geometries, Cull::None).ok().flatten().map(|h| h.geometry_id as usize)
}

/// Barra superior: logo, archivo, deshacer, herramientas y vista a la izquierda; menú y
/// exportar a la derecha. El lado derecho se reserva primero para que no desaparezca en una
/// ventana angosta; lo de la izquierda que no cabe se recorta.
fn top_bar(ui: &mut egui::Ui, app: &mut App, logo: Option<&egui::TextureHandle>, actions: &mut UiActions) {
    // En una ventana angosta, Exportar queda solo con su ícono y el nombre se oculta, para
    // que quepan todas las herramientas.
    let narrow = ui.available_width() < 1000.0;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.menu_button(theme::icon(icons::MENU, false), |ui| main_menu(ui, actions));
        let label = if narrow { "" } else { tr("Exportar STL…", "Export STL…") };
        let export = theme::primary_button(ui, app.selected.is_some(), icons::EXPORT, label)
            .on_hover_text(tr("Exportar STL… (el objeto seleccionado)", "Export STL… (the selected object)"))
            .on_disabled_hover_text(tr("Selecciona un objeto", "Select an object"));
        if export.clicked() {
            actions.export = app.selected;
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.shrink_clip_rect(ui.max_rect());
            ui.spacing_mut().item_spacing.x = 4.0;
            if let Some(logo) = logo {
                ui.add(egui::Image::new(logo).fit_to_exact_size(egui::vec2(24.0, 24.0)));
            }
            if !narrow {
                ui.label(theme::strong("simpleSTL"));
                if let Some(name) = app.project_path.as_ref().and_then(|p| p.file_stem()) {
                    let marker = if app.unsaved() { " •" } else { "" };
                    ui.label(format!("{}{marker}", name.to_string_lossy()))
                        .on_hover_text(app.project_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default());
                }
            }
            ui.separator();
            let open = format!("{} (Ctrl+O)", tr("Abrir proyecto, STL o SVG…", "Open project, STL or SVG…"));
            actions.open |= theme::icon_button(ui, icons::OPEN, &open).clicked();
            let save = format!("{} (Ctrl+S)", tr("Guardar proyecto", "Save project"));
            actions.save_project |= theme::icon_button_if(ui, !app.objects.is_empty() || app.project_path.is_some(), icons::SAVE, &save).clicked();
            ui.menu_button(theme::icon(icons::PRIMITIVES, false), |ui| {
                for primitive in Primitive::DEFAULTS {
                    if ui.button(format!("{}  {}", primitive_icon(&primitive), primitive.label())).clicked() {
                        actions.add_primitive = Some(primitive);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button(format!("{}  {}", icons::TEXT, tr("Texto", "Text"))).clicked() {
                    actions.add_primitive = Some(Primitive::default_text());
                    ui.close();
                }
                let svg = ui
                    .button(format!("{}  {}", icons::SVG, tr("Importar SVG…", "Import SVG…")))
                    .on_hover_text(tr("Extruir las figuras y trazos de un dibujo SVG", "Extrude the shapes and strokes of an SVG drawing"));
                if svg.clicked() {
                    actions.import_svg = true;
                    ui.close();
                }
            })
            .response
            .on_hover_text(tr("Agregar primitiva", "Add primitive"));
            ui.separator();
            let undo = format!("{} (Ctrl+Z)", tr("Deshacer", "Undo"));
            actions.undo = theme::icon_button_if(ui, app.history.can_undo(), icons::UNDO, &undo).clicked();
            let redo = format!("{} (Ctrl+Y)", tr("Rehacer", "Redo"));
            actions.redo = theme::icon_button_if(ui, app.history.can_redo(), icons::REDO, &redo).clicked();
            ui.separator();
            toolbar::tools(ui, app.selected.is_some(), &mut app.tool);
            ui.separator();
            actions.fit = theme::icon_button(ui, icons::FIT, tr("Encuadrar", "Fit view")).clicked();
        });
    });
}

/// Menú ☰ de la barra superior.
fn main_menu(ui: &mut egui::Ui, actions: &mut UiActions) {
    if ui.button(format!("{}  {}  (Ctrl+O)", icons::OPEN, tr("Abrir…", "Open…"))).clicked() {
        actions.open = true;
        ui.close();
    }
    if ui.button(format!("{}  {}  (Ctrl+S)", icons::SAVE, tr("Guardar proyecto", "Save project"))).clicked() {
        actions.save_project = true;
        ui.close();
    }
    if ui.button(format!("{}  {}  (Ctrl+Shift+S)", icons::SAVE, tr("Guardar proyecto como…", "Save project as…"))).clicked() {
        actions.save_project_as = true;
        ui.close();
    }
    ui.separator();
    ui.menu_button(format!("{}  {}", icons::LANGUAGE, tr("Idioma", "Language")), |ui| {
        // El cambio se ve en el siguiente cuadro.
        for lang in Lang::ALL {
            if ui.radio(i18n::current() == lang, lang.name()).clicked() {
                i18n::set(lang);
            }
        }
    });
}

fn primitive_icon(primitive: &Primitive) -> &'static str {
    match primitive {
        Primitive::Box { .. } => icons::BOX,
        Primitive::Sphere { .. } => icons::SPHERE,
        Primitive::Cylinder { .. } => icons::CYLINDER,
        Primitive::Cone { .. } => icons::CONE,
        Primitive::Tube { .. } => icons::TUBE,
        Primitive::RoundedBox { .. } => icons::ROUNDED_BOX,
        Primitive::Text { .. } => icons::TEXT,
        Primitive::Svg { .. } => icons::SVG,
    }
}

/// Booleanas de la selección: la lista de operandos (la base primero) y los botones de
/// cada operación, con vista previa al pasar el ratón.
fn combine_section(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions) {
    let ids = app.selection();
    theme::section_title(ui, &format!("{} ({})", tr("Combinar", "Combine"), ids.len()));
    if ids.len() < 2 {
        ui.weak(tr(
            "Elige los objetos a combinar: Ctrl+clic (o clic, con la herramienta Booleana) en el visor o en la lista.",
            "Pick the objects to combine: Ctrl+click (or click, with the Boolean tool) in the view or the list.",
        ));
        return;
    }
    let (mut new_base, mut remove) = (None, None);
    for (k, &i) in ids.iter().enumerate() {
        ui.horizontal(|ui| {
            let name = app.objects[i].name.as_str();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::mini(ui, true, icons::CANCEL, tr("Quitar de la selección", "Remove from selection")).clicked() {
                    remove = Some(i);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if k == 0 {
                        ui.add(egui::Label::new(theme::strong(name)).truncate());
                        ui.weak(tr("base", "base"));
                    } else {
                        let label = ui.add(egui::Button::selectable(false, name).truncate());
                        if label.on_hover_text(tr("Usar como base", "Use as base")).clicked() {
                            new_base = Some(i);
                        }
                    }
                });
            });
        });
    }
    if let Some(i) = new_base {
        app.set_base(i);
    }
    if let Some(i) = remove {
        app.toggle_selected(i);
    }

    let problem = app.boolean_problem();
    let names: Vec<&str> = app.selection().into_iter().map(|i| app.objects[i].name.as_str()).collect();
    let others = match &names[1..] {
        rest if rest.len() > 3 => format!("{} {}", rest.len(), tr("objetos", "objects")),
        rest => rest.join(", "),
    };
    let n = names.len();
    let descriptions = [
        (BooleanOp::Union, icons::UNION, tr("Unir", "Union"), match i18n::current() {
            Lang::Es => format!("Une los {n} objetos en un solo sólido"),
            Lang::En => format!("Joins the {n} objects into one solid"),
        }),
        (BooleanOp::Difference, icons::DIFFERENCE, tr("Restar", "Subtract"), match i18n::current() {
            Lang::Es => format!("Quita {others} de {}", names[0]),
            Lang::En => format!("Removes {others} from {}", names[0]),
        }),
        (BooleanOp::Intersection, icons::INTERSECTION, tr("Intersecar", "Intersect"), match i18n::current() {
            Lang::Es => format!("Deja solo el volumen común a los {n} objetos"),
            Lang::En => format!("Keeps only the volume shared by the {n} objects"),
        }),
    ];
    ui.horizontal_wrapped(|ui| {
        for (op, icon, label, description) in descriptions {
            let state = match app.preview(op).map(|p| &p.state) {
                Some(PreviewState::Computing(_)) => Some(tr("Calculando la vista previa…", "Computing the preview…").to_string()),
                Some(PreviewState::Done { result: (Ok(None), _), .. }) => Some(tr("El resultado es vacío", "The result is empty").to_string()),
                Some(PreviewState::Done { result: (Err(e), _), .. }) => Some(e.clone()),
                _ => None,
            };
            let hint = match &state {
                Some(state) => format!("{description}\n{state}"),
                None => description,
            };
            let button = theme::primary_button(ui, problem.is_none(), icon, label)
                .on_hover_text(hint)
                .on_disabled_hover_text(problem.clone().unwrap_or_default());
            if button.hovered() && problem.is_none() {
                actions.boolean_hover = Some(op);
            }
            if button.clicked() {
                actions.boolean = Some(op);
            }
        }
    });
    match problem {
        Some(problem) => {
            ui.colored_label(pal().warning, problem);
        }
        None => {
            ui.weak(tr(
                "Pasa el ratón por una operación para ver el resultado. Los originales quedan ocultos.",
                "Hover an operation to preview the result. The originals are hidden.",
            ));
        }
    }
}

fn side_panel(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions) {
    egui::Panel::bottom("status").show_inside(ui, |ui| {
        if !app.status.is_empty() {
            ui.label(&app.status);
        }
        ui.weak(tr("Todas las medidas están en mm", "All measurements are in mm"));
        ui.weak(format!("{} {} mm", tr("Base z = 0 · grilla cada", "Base z = 0 · grid every"), app.grid_spacing));
        ui.weak(tr(
            "Clic: seleccionar · Izq: orbitar · Der/Medio: desplazar · Rueda: zoom",
            "Click: select · Left: orbit · Right/Middle: pan · Wheel: zoom",
        ));
    });
    egui::ScrollArea::vertical().show(ui, |ui| panel_contents(ui, app, actions));
}

#[derive(Clone, Copy)]
enum ObjectAction {
    Rename,
    Clone,
    Export,
    Delete,
    Array,
}

/// Menú de un objeto de la lista (botón "…" o clic derecho sobre el nombre).
fn object_menu(ui: &mut egui::Ui) -> Option<ObjectAction> {
    let mut action = None;
    if ui.button(format!("{}  {}", icons::RENAME, tr("Renombrar", "Rename"))).clicked() {
        action = Some(ObjectAction::Rename);
    }
    if ui.button(format!("{}  {}", icons::CLONE, tr("Clonar (Ctrl+D)", "Clone (Ctrl+D)"))).clicked() {
        action = Some(ObjectAction::Clone);
    }
    if ui.button(format!("{}  {}", icons::ARRAY, tr("Clonar en matriz…", "Clone as array…"))).clicked() {
        action = Some(ObjectAction::Array);
    }
    if ui.button(format!("{}  {}", icons::EXPORT, tr("Exportar STL…", "Export STL…"))).clicked() {
        action = Some(ObjectAction::Export);
    }
    ui.separator();
    if ui.button(egui::RichText::new(format!("{}  {}", icons::DELETE, tr("Eliminar", "Delete"))).color(pal().error)).clicked() {
        action = Some(ObjectAction::Delete);
    }
    if action.is_some() {
        ui.close();
    }
    action
}

/// Ojo para mostrar u ocultar un objeto.
fn eye_toggle(ui: &mut egui::Ui, visible: &mut bool) {
    let (icon, help) = if *visible { (icons::VISIBLE, tr("Ocultar", "Hide")) } else { (icons::HIDDEN, tr("Mostrar", "Show")) };
    if theme::mini(ui, *visible, icon, help).clicked() {
        *visible = !*visible;
    }
}

fn panel_contents(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        theme::section_title(ui, tr("Objetos", "Objects"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(app.objects.len().to_string()).small().color(pal().text_soft));
        });
    });
    if app.objects.is_empty() {
        ui.weak(tr(
            "Ninguno cargado. Abre un STL o agrega una primitiva desde la barra superior.",
            "None loaded. Open an STL or add a primitive from the top bar.",
        ));
    }
    let selection = app.selection();
    let mut clicked = None;
    for (i, obj) in app.objects.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            eye_toggle(ui, &mut obj.visible);
            let see_through = obj.opacity < 1.0;
            let (icon, help) = if see_through {
                (icons::TRANSLUCENT, tr("Volver a opaco", "Make opaque"))
            } else {
                (icons::OPAQUE, tr("Transparentar (ver lo que tiene adentro)", "Make see-through (show what is inside)"))
            };
            if theme::mini(ui, see_through, icon, help).clicked() {
                obj.set_opacity(if see_through { 1.0 } else { SEE_THROUGH });
            }
            let mut color = obj.color;
            if ui.color_edit_button_srgb(&mut color).changed() {
                obj.set_color(color);
            }

            if let Some((_, text)) = app.renaming.as_mut().filter(|(r, _)| *r == i) {
                let edit = ui.add(egui::TextEdit::singleline(text).desired_width(ui.available_width() - 8.0));
                if std::mem::take(&mut app.rename_needs_focus) {
                    edit.request_focus();
                }
                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    app.renaming = None;
                } else if edit.lost_focus() {
                    // Enter o clic afuera confirman; un nombre vacío deja el anterior.
                    let name = text.trim();
                    if !name.is_empty() {
                        obj.name = name.to_string();
                    }
                    app.renaming = None;
                }
                return;
            }

            let mut menu_action = None;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button(egui::RichText::new(icons::MORE).size(15.0), |ui| menu_action = object_menu(ui));
                let label = ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    // Truncado al ancho libre: un nombre largo no debe tapar el botón de menú.
                    let button = egui::Button::selectable(selection.contains(&i), obj.name.as_str()).truncate();
                    ui.add(button).on_hover_text(&obj.name)
                });
                let label = label.inner;
                if label.clicked() {
                    let extend = ui.input(|i| i.modifiers.ctrl || i.modifiers.shift || i.modifiers.command);
                    clicked = Some((i, extend || app.tool == Some(Tool::Boolean)));
                }
                if label.double_clicked() {
                    menu_action = Some(ObjectAction::Rename);
                }
                label.context_menu(|ui| menu_action = object_menu(ui).or(menu_action));
            });
            match menu_action {
                Some(ObjectAction::Rename) => {
                    app.renaming = Some((i, obj.name.clone()));
                    app.rename_needs_focus = true;
                }
                Some(ObjectAction::Clone) => actions.clone = Some(i),
                Some(ObjectAction::Array) => {
                    clicked = Some((i, false));
                    app.array = Some(ArrayParams { object: i, columns: 2, rows: 2, gap_x: 5.0, gap_y: 5.0 });
                }
                Some(ObjectAction::Export) => actions.export = Some(i),
                Some(ObjectAction::Delete) => actions.delete = Some(i),
                None => {}
            }
        });
    }
    match clicked {
        Some((i, true)) => app.toggle_selected(i),
        Some((i, false)) => app.select_only(Some(i)),
        None => {}
    }

    if app.also.len() + usize::from(app.selected.is_some()) >= 2 || app.tool == Some(Tool::Boolean) {
        ui.separator();
        combine_section(ui, app, actions);
    }

    let mut new_opacity = None;
    if let Some(obj) = app.selected.and_then(|i| app.objects.get(i)) {
        ui.separator();
        ui.label(theme::strong(&obj.name));
        let (local_min, local_max) = obj.mesh.bounding_box();
        let s = obj.pose.scale;
        let size = local_max - local_min;
        let size = vec3(size.x * s.x, size.y * s.y, size.z * s.z);
        let closed = obj.topology.is_closed();
        let volume = obj.mesh.volume() * s.x * s.y * s.z;
        // Cerrada pero con volumen negativo: las caras apuntan hacia adentro.
        let inverted = closed && volume < 0.0;
        egui::Grid::new("info").num_columns(2).show(ui, |ui| {
            ui.label(tr("Triángulos", "Triangles"));
            ui.label(obj.mesh.triangles.len().to_string());
            ui.end_row();
            ui.label(tr("Vértices", "Vertices"));
            ui.label(obj.mesh.vertices.len().to_string());
            ui.end_row();
            ui.label(tr("Tamaño", "Size"));
            ui.label(format!("{:.2} × {:.2} × {:.2}", size.x, size.y, size.z));
            ui.end_row();
            ui.label(tr("Cerrada", "Closed"));
            if !closed {
                ui.colored_label(
                    pal().error,
                    {
                        let (boundary, bad) = (obj.topology.boundary_edges, obj.topology.bad_edges);
                        match i18n::current() {
                            Lang::Es => format!("no ({boundary} bordes, {bad} defectuosas)"),
                            Lang::En => format!("no ({boundary} boundary, {bad} defective)"),
                        }
                    },
                );
            } else if inverted {
                ui.colored_label(pal().error, tr("sí, con normales invertidas", "yes, with inverted normals"));
            } else {
                ui.colored_label(pal().success, tr("sí", "yes"));
            }
            ui.end_row();
            if closed {
                ui.label(tr("Volumen", "Volume"));
                ui.label(format!("{:.2}", volume.abs()));
                ui.end_row();
            }
            ui.label(tr("Opacidad", "Opacity"));
            let mut percent = obj.opacity * 100.0;
            let slider = egui::Slider::new(&mut percent, MIN_OPACITY * 100.0..=100.0).suffix(" %").max_decimals(0);
            let hint = tr("Se aplica a todos los objetos seleccionados", "Applies to all selected objects");
            if ui.add(slider).on_hover_text(hint).changed() {
                new_opacity = Some(percent / 100.0);
            }
            ui.end_row();
        });
        if !closed || inverted {
            let button = theme::button(ui, true, icons::REPAIR, tr("Reparar malla", "Repair mesh")).on_hover_text(tr(
                "Suelda vértices, quita triángulos duplicados, orienta las caras y cierra agujeros",
                "Welds vertices, removes duplicate triangles, orients faces and fills holes",
            ));
            if button.clicked() {
                actions.repair = app.selected;
            }
        }
        if let (Some(primitive), Some(i)) = (obj.primitive.clone(), app.selected) {
            let mut load_font = false;
            if let Some(resized) = dimensions_section(ui, primitive, &mut load_font) {
                actions.resize = Some((i, resized));
            }
            if load_font {
                actions.load_font = Some(i);
            }
        }
    }
    if let Some(opacity) = new_opacity {
        for i in app.selection() {
            app.objects[i].set_opacity(opacity);
        }
    }
    if app.array.is_some_and(|a| Some(a.object) == app.selected) {
        ui.separator();
        array_section(ui, app, actions);
    }

    if app.selected.is_some() || app.tool.is_some() {
        ui.separator();
        tool_section(ui, app, actions);
    }
}

/// Parámetros editables de una primitiva. Devuelve los nuevos si el usuario cambió alguno.
fn dimensions_section(ui: &mut egui::Ui, mut primitive: Primitive, load_font: &mut bool) -> Option<Primitive> {
    let mut changed = false;
    let mut length = |ui: &mut egui::Ui, label: &str, value: &mut f32| {
        ui.label(label);
        let drag = egui::DragValue::new(value).range(primitives::MIN_SIZE..=f32::MAX).speed(0.1).max_decimals(2);
        changed |= ui.add(drag).changed();
        ui.end_row();
    };
    let title = match primitive {
        Primitive::Text { .. } => tr("Texto", "Text"),
        Primitive::Svg { .. } => "SVG",
        _ => tr("Dimensiones", "Dimensions"),
    };
    theme::section_title(ui, title);
    let mut segments_changed = false;
    egui::Grid::new("dimensions").num_columns(2).show(ui, |ui| match &mut primitive {
        Primitive::Box { size } => {
            let names = [tr("Ancho (X)", "Width (X)"), tr("Fondo (Y)", "Depth (Y)"), tr("Alto (Z)", "Height (Z)")];
            for (name, value) in names.into_iter().zip(size.iter_mut()) {
                length(ui, name, value);
            }
        }
        Primitive::Sphere { radius, segments } => {
            length(ui, tr("Radio", "Radius"), radius);
            ui.label(tr("Segmentos", "Segments"));
            segments_changed = ui.add(egui::DragValue::new(segments).range(primitives::SEGMENTS)).changed();
        }
        Primitive::Cylinder { radius, height, segments } => {
            length(ui, tr("Radio", "Radius"), radius);
            length(ui, tr("Alto", "Height"), height);
            ui.label(tr("Segmentos", "Segments"));
            segments_changed = ui.add(egui::DragValue::new(segments).range(primitives::SEGMENTS)).changed();
        }
        Primitive::Cone { radius_bottom, radius_top, height, segments } => {
            length(ui, tr("Radio inferior", "Bottom radius"), radius_bottom);
            // El superior puede ser 0 (punta); el inferior no, o el sólido sería vacío.
            ui.label(tr("Radio superior", "Top radius"));
            let drag = egui::DragValue::new(radius_top).range(0.0..=f32::MAX).speed(0.1).max_decimals(2);
            segments_changed |= ui.add(drag).changed();
            ui.end_row();
            length(ui, tr("Alto", "Height"), height);
            ui.label(tr("Segmentos", "Segments"));
            segments_changed |= ui.add(egui::DragValue::new(segments).range(primitives::SEGMENTS)).changed();
        }
        Primitive::Tube { radius_outer, radius_inner, height, segments } => {
            length(ui, tr("Radio exterior", "Outer radius"), radius_outer);
            length(ui, tr("Radio del agujero", "Hole radius"), radius_inner);
            length(ui, tr("Alto", "Height"), height);
            ui.label(tr("Segmentos", "Segments"));
            segments_changed = ui.add(egui::DragValue::new(segments).range(primitives::SEGMENTS)).changed();
        }
        Primitive::RoundedBox { size, radius, segments } => {
            let names = [tr("Ancho (X)", "Width (X)"), tr("Fondo (Y)", "Depth (Y)"), tr("Alto (Z)", "Height (Z)")];
            for (name, value) in names.into_iter().zip(size.iter_mut()) {
                length(ui, name, value);
            }
            // 0 deja esquinas vivas; la mitad del lado menor, una ranura.
            ui.label(tr("Radio de esquinas", "Corner radius"));
            let drag = egui::DragValue::new(radius).range(0.0..=f32::MAX).speed(0.1).max_decimals(2);
            segments_changed |= ui.add(drag).changed();
            ui.end_row();
            ui.label(tr("Segmentos", "Segments"));
            segments_changed |= ui.add(egui::DragValue::new(segments).range(primitives::SEGMENTS)).changed();
        }
        Primitive::Text { text, font, height, depth, align } => {
            ui.label(tr("Contenido", "Content"));
            let edit = egui::TextEdit::multiline(text).desired_rows(2).desired_width(f32::INFINITY);
            segments_changed |= ui.add(edit).changed();
            ui.end_row();
            ui.label(tr("Fuente", "Font"));
            if let Some(new_font) = font_picker(ui, font) {
                *font = new_font;
                segments_changed = true;
            }
            ui.end_row();
            ui.label("");
            let button = theme::button(ui, true, icons::OPEN, tr("Cargar fuente…", "Load font…"))
                .on_hover_text(tr("Usar un archivo .ttf u .otf descargado", "Use a downloaded .ttf or .otf file"));
            *load_font |= button.clicked();
            ui.end_row();
            length(ui, tr("Altura de letra", "Letter height"), height);
            length(ui, tr("Profundidad", "Depth"), depth);
            ui.label(tr("Alineación", "Alignment"));
            ui.horizontal(|ui| {
                let options = [
                    (text::Align::Left, icons::ALIGN_LEFT, tr("Izquierda", "Left")),
                    (text::Align::Center, icons::ALIGN_CENTER, tr("Centro", "Center")),
                    (text::Align::Right, icons::ALIGN_RIGHT, tr("Derecha", "Right")),
                ];
                for (value, icon, hint) in options {
                    if theme::toggle(ui, true, *align == value, icon, hint).clicked() && *align != value {
                        *align = value;
                        segments_changed = true;
                    }
                }
            });
            ui.end_row();
        }
        Primitive::Svg { shape, width, depth } => {
            ui.label(tr("Archivo", "File"));
            ui.label(&shape.name);
            ui.end_row();
            length(ui, tr("Ancho (X)", "Width (X)"), width);
            // El alto sigue la proporción del dibujo; editarlo cambia el ancho.
            let aspect = (shape.size[1] / shape.size[0]) as f32;
            let mut height = *width * aspect;
            ui.label(tr("Alto (Y)", "Height (Y)"));
            let drag = egui::DragValue::new(&mut height).range(primitives::MIN_SIZE..=f32::MAX).speed(0.1).max_decimals(2);
            if ui.add(drag).changed() {
                *width = height / aspect;
                segments_changed = true;
            }
            ui.end_row();
            length(ui, tr("Profundidad", "Depth"), depth);
        }
    });
    (changed || segments_changed).then(|| primitive.normalized())
}

/// Selectores de familia y estilo. Devuelve la fuente elegida si cambió.
fn font_picker(ui: &mut egui::Ui, font: &text::FontSpec) -> Option<text::FontSpec> {
    let families = text::families();
    let mut chosen = None;
    ui.vertical(|ui| {
        let filter_id = ui.id().with("font_filter");
        let mut filter = ui.data_mut(|d| d.get_temp::<String>(filter_id)).unwrap_or_default();
        egui::ComboBox::from_id_salt("font_family")
            .selected_text(&font.family)
            .width(ui.available_width())
            .height(320.0)
            .show_ui(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut filter).hint_text(tr("Buscar…", "Search…")));
                let needle = filter.to_lowercase();
                for family in families.iter().filter(|f| f.name.to_lowercase().contains(&needle)) {
                    if ui.selectable_label(family.name == font.family, &family.name).clicked() && family.name != font.family {
                        // Se mantiene el estilo si la familia nueva lo tiene.
                        let face = family.faces.iter().find(|f| f.style == font.style).or(family.faces.first());
                        chosen = face.cloned();
                    }
                }
            });
        ui.data_mut(|d| d.insert_temp(filter_id, filter));
        let faces = families.iter().find(|f| f.name == font.family).map(|f| f.faces.as_slice()).unwrap_or_default();
        if faces.len() > 1 {
            egui::ComboBox::from_id_salt("font_style")
                .selected_text(&font.style)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for face in faces {
                        if ui.selectable_label(face.style == font.style, &face.style).clicked() && face != font {
                            chosen = Some(face.clone());
                        }
                    }
                });
        }
    });
    chosen
}

/// Opciones de la herramienta activa (solo esa) para el objeto seleccionado.
fn tool_section(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions) {
    let Some(tool) = app.tool else {
        ui.weak(tr(
            "Herramientas en la barra superior: Mover (M), Rotar (R), Escalar (S), Corte (C), Booleana (B), Apoyar en cara (F), Medir (L), Regla (G). Esc cierra la activa.",
            "Tools in the top bar: Move (M), Rotate (R), Scale (S), Cut (C), Boolean (B), Place on face (F), Measure (L), Ruler (G). Esc closes the active one.",
        ));
        return;
    };
    ui.label(theme::strong(format!("{}  {}", tool.icon(), tool.label())));
    match tool {
        Tool::Measure => return measure_section(ui, app),
        Tool::Ruler => return ruler_section(ui, app),
        _ => {}
    }
    let Some(i) = app.selected else { return };
    let pose = app.objects[i].pose;
    match tool {
        Tool::Move => {
            let mut pose = pose;
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(tr("Posición", "Position"));
                for c in [&mut pose.translation.x, &mut pose.translation.y, &mut pose.translation.z] {
                    changed |= ui.add(egui::DragValue::new(c).speed(0.1).max_decimals(2)).changed();
                }
            });
            if changed {
                actions.pose = Some((i, pose));
            }
            ui.weak(tr("Arrastra las flechas. Ctrl: pasos de 1.", "Drag the arrows. Ctrl: steps of 1."));
            if !app.rulers.is_empty() {
                ui.weak(tr(
                    "Al arrastrar, los bordes, el centro, las esquinas y los centros de agujeros se enganchan a las marcas de las reglas.",
                    "While dragging, the edges, center, corners and hole centers snap to the ruler marks.",
                ));
            }
        }
        Tool::Rotate => {
            if theme::button(ui, true, icons::RESET, tr("Restablecer rotación", "Reset rotation")).clicked() {
                actions.pose = Some((i, Pose { rotation: Pose::at(pose.translation).rotation, ..pose }));
            }
            ui.weak(tr("Arrastra los anillos. Ctrl: pasos de 15°.", "Drag the rings. Ctrl: steps of 15°."));
        }
        Tool::Scale => scale_section(ui, app, actions, i),
        Tool::Cut => cut_section(ui, app, actions, i),
        Tool::Boolean => {
            ui.weak(tr("Con esta herramienta, un clic agrega o quita objetos de la selección.", "With this tool, a click adds or removes objects from the selection."));
        }
        Tool::Measure | Tool::Ruler => {}
        Tool::PlaceOnFace => {
            ui.checkbox(&mut app.align_on_place, tr("Alinear con los ejes X/Y", "Align with the X/Y axes")).on_hover_text(tr(
                "Tras apoyar, gira sobre Z para que las caras verticales miren a ±X o ±Y",
                "After placing, rotates about Z so the vertical faces point to ±X or ±Y",
            ));
            match app.facets.as_ref().map(|c| c.facets.candidates.len()) {
                Some(0) => ui.weak(tr(
                    "No hay caras planas estables (p. ej. superficies curvas).",
                    "No stable flat faces (e.g. curved surfaces).",
                )),
                Some(n) => ui.label(match i18n::current() {
                    Lang::Es => format!("{n} caras disponibles: haz clic en una para apoyar el objeto sobre ella."),
                    Lang::En => format!("{n} faces available: click one to place the object on it."),
                }),
                None => ui.weak(tr("Calculando…", "Computing…")),
            };
        }
    }
}

/// Escala por eje (en los ejes del objeto), en porcentaje o como medida objetivo.
fn scale_section(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions, i: usize) {
    let obj = &app.objects[i];
    let (local_min, local_max) = obj.mesh.bounding_box();
    let base = local_max - local_min;
    let scale = obj.pose.scale;
    ui.checkbox(&mut app.scale_locked, tr("Escala uniforme", "Uniform scale"))
        .on_hover_text(tr("Cualquier eje escala los tres por igual", "Any axis scales all three equally"));
    let mut factor: Option<(usize, f32)> = None;
    egui::Grid::new("scale").num_columns(3).show(ui, |ui| {
        ui.label("");
        ui.label("%");
        ui.label(tr("Tamaño", "Size"));
        ui.end_row();
        for (k, axis) in Axis::ALL.into_iter().enumerate() {
            ui.label(egui::RichText::new(axis.name()).color(axis.color()));
            let mut percent = scale[k] * 100.0;
            let drag = egui::DragValue::new(&mut percent).range(MIN_SCALE * 100.0..=f32::MAX).speed(0.5).max_decimals(2).suffix(" %");
            if ui.add(drag).changed() {
                factor = Some((k, percent / 100.0 / scale[k]));
            }
            let mut size = base[k] * scale[k];
            let drag = egui::DragValue::new(&mut size).range(primitives::MIN_SIZE..=f32::MAX).speed(0.1).max_decimals(2);
            if ui.add_enabled(base[k] > 0.0, drag).changed() {
                factor = Some((k, size / (base[k] * scale[k])));
            }
            ui.end_row();
        }
    });
    if let Some((k, f)) = factor {
        let mut new = scale;
        if app.scale_locked {
            new *= f;
        } else {
            new[k] *= f;
        }
        actions.scale = Some((i, new));
    }
    if theme::button(ui, true, icons::RESET, tr("Restablecer escala", "Reset scale")).clicked() {
        actions.scale = Some((i, vec3(1.0, 1.0, 1.0)));
    }
    ui.weak(tr(
        "Arrastra los cubos del manipulador; el círculo escala en todos los ejes. Ctrl: pasos de 10 %. Los ejes son los del objeto.",
        "Drag the manipulator cubes; the circle scales all axes. Ctrl: steps of 10 %. Axes are the object's own.",
    ));
}

/// "Clonar en matriz": columnas × filas con un hueco entre piezas.
fn array_section(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions) {
    let Some(params) = app.array.as_mut() else { return };
    ui.label(theme::strong(format!("{}  {}", icons::ARRAY, tr("Clonar en matriz", "Clone as array"))));
    egui::Grid::new("array").num_columns(2).show(ui, |ui| {
        ui.label(tr("Columnas (X)", "Columns (X)"));
        ui.add(egui::DragValue::new(&mut params.columns).range(1..=20));
        ui.end_row();
        ui.label(tr("Filas (Y)", "Rows (Y)"));
        ui.add(egui::DragValue::new(&mut params.rows).range(1..=20));
        ui.end_row();
        ui.label(tr("Hueco X", "Gap X"));
        ui.add(egui::DragValue::new(&mut params.gap_x).range(0.0..=f32::MAX).speed(0.1).max_decimals(2));
        ui.end_row();
        ui.label(tr("Hueco Y", "Gap Y"));
        ui.add(egui::DragValue::new(&mut params.gap_y).range(0.0..=f32::MAX).speed(0.1).max_decimals(2));
        ui.end_row();
    });
    let total = params.columns * params.rows;
    ui.weak(match i18n::current() {
        Lang::Es => format!("{total} piezas en total ({} copias nuevas). El hueco es la distancia libre entre piezas.", total - 1),
        Lang::En => format!("{total} pieces in total ({} new copies). The gap is the free distance between pieces.", total - 1),
    });
    ui.horizontal(|ui| {
        actions.create_array = theme::primary_button(ui, total > 1, icons::OK, tr("Crear", "Create")).clicked();
        if theme::button(ui, true, icons::CANCEL, tr("Cancelar", "Cancel")).clicked() {
            app.array = None;
        }
    });
}

/// Eje de Medir y Regla: automático (el dominante) o fijado.
fn axis_selector(ui: &mut egui::Ui, lock: &mut Option<Axis>) {
    ui.horizontal(|ui| {
        ui.label(tr("Eje", "Axis"));
        ui.selectable_value(lock, None, tr("Auto", "Auto"));
        for axis in Axis::ALL {
            ui.selectable_value(lock, Some(axis), egui::RichText::new(axis.name()).color(axis.color()));
        }
    });
}

fn measure_section(ui: &mut egui::Ui, app: &mut App) {
    ui.weak(tr(
        "Haz clic en dos puntos. El cursor se engancha a centros de agujeros, esquinas y aristas. X/Y/Z fijan el eje.",
        "Click two points. The cursor snaps to hole centers, corners and edges. X/Y/Z lock the axis.",
    ));
    axis_selector(ui, &mut app.axis_lock);
    let hover = app.hover_snap.map(|s| s.position);
    match (app.measurement.a, app.measurement.b.or(hover)) {
        (Some(a), Some(b)) => {
            let axis = measure::axis_between(a, b, app.axis_lock);
            let value = (b - a).dot(axis.unit()).abs();
            ui.label(egui::RichText::new(format!("{value:.2}  ({})", axis.name())).size(18.0).color(axis.color()));
            let d = b - a;
            ui.weak(format!("ΔX {:.2} · ΔY {:.2} · ΔZ {:.2}", d.x, d.y, d.z));
        }
        (Some(_), None) => {
            ui.weak(tr("Haz clic en el segundo punto.", "Click the second point."));
        }
        _ => {
            ui.weak(tr("Haz clic en el primer punto.", "Click the first point."));
        }
    }
}

fn ruler_section(ui: &mut egui::Ui, app: &mut App) {
    ui.weak(tr(
        "Haz clic donde empieza y luego hacia dónde se extiende. Al mover un objeto, se engancha a las marcas.",
        "Click where it starts, then where it extends to. Moving objects snap to its marks.",
    ));
    axis_selector(ui, &mut app.axis_lock);
    ui.label(tr("Reglas nuevas:", "New rulers:"));
    ruler_marks_editor(ui, &mut app.ruler_marks, &mut app.ruler_spacing, &mut app.ruler_split, &mut app.ruler_divisions);
    let mut remove = None;
    for (k, ruler) in app.rulers.iter_mut().enumerate() {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(ruler.axis.name()).strong().color(ruler.axis.color()));
            ui.add(egui::DragValue::new(&mut ruler.length).range(measure::MIN_SPACING..=f32::MAX).speed(0.1).max_decimals(2).suffix(" mm"))
                .on_hover_text(tr("Largo", "Length"));
            if theme::mini(ui, true, icons::DELETE, tr("Quitar", "Remove")).clicked() {
                remove = Some(k);
            }
        });
        // Al desactivar un juego de marcas se recuerda su valor por si se vuelve a activar.
        let (mut marks, mut spacing) = (ruler.spacing.is_some(), ruler.spacing.unwrap_or(app.ruler_spacing));
        let (mut split, mut divisions) = (ruler.divisions.is_some(), ruler.divisions.unwrap_or(app.ruler_divisions));
        ruler_marks_editor(ui, &mut marks, &mut spacing, &mut split, &mut divisions);
        ruler.spacing = marks.then_some(spacing);
        ruler.divisions = split.then_some(divisions);
    }
    if let Some(k) = remove {
        app.rulers.remove(k);
    }
}

/// Los dos juegos de marcas de una regla, que pueden convivir: cada tantos mm y en N
/// partes iguales.
fn ruler_marks_editor(ui: &mut egui::Ui, marks: &mut bool, spacing: &mut f32, split: &mut bool, divisions: &mut u32) {
    ui.horizontal(|ui| {
        ui.checkbox(marks, tr("Marcas cada", "Marks every"));
        ui.add_enabled(*marks, egui::DragValue::new(spacing).range(measure::MIN_SPACING..=f32::MAX).speed(0.1).max_decimals(2).suffix(" mm"));
    });
    ui.horizontal(|ui| {
        ui.checkbox(split, tr("Dividir en", "Divide into"));
        ui.add_enabled(*split, egui::DragValue::new(divisions).range(measure::DIVISIONS).speed(0.1));
        ui.label(tr("partes iguales", "equal parts"));
    });
}

fn cut_section(ui: &mut egui::Ui, app: &mut App, actions: &mut UiActions, i: usize) {
    let obj = &app.objects[i];
    let closed = obj.topology.is_closed();
    let bbox = obj.world_bbox;

    ui.horizontal(|ui| {
        ui.label(tr("Orientar", "Orient"));
        for (k, name) in AXES.iter().enumerate() {
            if ui.button(*name).on_hover_text(format!("{} {name}", tr("Normal según", "Normal along"))).clicked() {
                // Rotación que lleva la normal base (+Z) al eje elegido.
                app.cut_pose.rotation = match k {
                    0 => Quat::from_angle_y(degrees(90.0)),
                    1 => Quat::from_angle_x(degrees(-90.0)),
                    _ => Pose::at(vec3(0.0, 0.0, 0.0)).rotation,
                };
            }
        }
    });

    let n = app.cut_pose.rotation * vec3(0.0, 0.0, 1.0);
    let (lo, hi) = normal_range(bbox, n);
    let current = n.dot(app.cut_pose.translation);
    let mut offset = current;
    ui.horizontal(|ui| {
        ui.label(tr("Desplazamiento", "Offset"));
        let drag = egui::DragValue::new(&mut offset).range(lo..=hi).speed((hi - lo) * 0.005).max_decimals(2);
        if ui.add(drag).changed() {
            app.cut_pose.translation += n * (offset - current);
        }
    });
    ui.weak(tr(
        "Arrastra la flecha para desplazar el plano y los anillos para inclinarlo.",
        "Drag the arrow to move the plane and the rings to tilt it.",
    ));
    if !app.rulers.is_empty() {
        ui.weak(tr(
            "Al desplazarlo, se engancha a las marcas de las reglas que cruza.",
            "While moving it, it snaps to the marks of the rulers it crosses.",
        ));
    }
    let button = theme::primary_button(ui, closed, icons::CUT, tr("Cortar", "Cut"));
    actions.cut = button.on_disabled_hover_text(tr("La malla debe ser cerrada", "The mesh must be closed")).clicked();

    ui.separator();
    ui.horizontal(|ui| {
        ui.checkbox(&mut app.section_multi, tr("Varias secciones, cada", "Multiple sections, every"));
        let step = egui::DragValue::new(&mut app.section_step).range(0.1..=(hi - lo).max(0.1)).speed(0.1).max_decimals(2).suffix(" mm");
        ui.add_enabled(app.section_multi, step);
    });
    let count = app.section_offsets(i).len();
    let has_section = app.section_preview.as_ref().is_some_and(|p| !p.loops.is_empty());
    let (label, enabled) = if app.section_multi {
        (format!("{} ({count})…", tr("Exportar secciones", "Export sections")), count > 0)
    } else {
        (format!("{}…", tr("Exportar sección", "Export section")), has_section)
    };
    let button = theme::button(ui, enabled, icons::SECTION, &label);
    actions.export_section = button.on_disabled_hover_text(tr("El plano no atraviesa el objeto", "The plane does not cross the object")).clicked();
    ui.weak(tr(
        "Guarda el contorno de la sección en SVG o DXF (mm, en los ejes del plano). Varias secciones van en archivos numerados.",
        "Saves the section outline as SVG or DXF (mm, in the plane's axes). Multiple sections go to numbered files.",
    ));
}

/// Rango de `n · p` sobre la caja `bbox`: la proyección de sus esquinas sobre la normal.
fn normal_range((min, max): (Vec3, Vec3), n: Vec3) -> (f32, f32) {
    (0..8)
        .map(|k| vec3(if k & 1 == 0 { min.x } else { max.x }, if k & 2 == 0 { min.y } else { max.y }, if k & 4 == 0 { min.z } else { max.z }))
        .fold((f32::MAX, f32::MIN), |(lo, hi), c| (lo.min(n.dot(c)), hi.max(n.dot(c))))
}

#[cfg(test)]
mod tests {
    use super::{BooleanOp, array_offsets, combined_name, copy_name, shift_after_remove, uniform_factor, window_icon};

    #[test]
    fn indices_shift_after_removing_an_object() {
        assert_eq!(shift_after_remove(1, 3), Some(1));
        assert_eq!(shift_after_remove(3, 3), None);
        assert_eq!(shift_after_remove(5, 3), Some(4));
    }

    #[test]
    fn combined_names_shorten_long_lists() {
        assert_eq!(combined_name(&["Cubo 1", "Esfera 2"], BooleanOp::Union), "Cubo 1 + Esfera 2");
        assert_eq!(combined_name(&["A", "B", "C"], BooleanOp::Difference), "A − B − C");
        let long = combined_name(&["A", "B", "C", "D", "E"], BooleanOp::Intersection);
        assert!(long.starts_with("A & 4 "), "{long}");
    }

    #[test]
    fn window_icon_decodes() {
        assert!(window_icon().is_some());
    }
    use three_d::vec3;

    #[test]
    fn array_offsets_use_size_plus_gap_and_skip_the_original() {
        let offsets = array_offsets(3, 2, vec3(20.0, 10.0, 5.0), 5.0, 8.0);
        assert_eq!(offsets.len(), 5);
        assert!(!offsets.contains(&vec3(0.0, 0.0, 0.0)));
        assert!(offsets.contains(&vec3(50.0, 0.0, 0.0)));
        assert!(offsets.contains(&vec3(25.0, 18.0, 0.0)));
        assert!(array_offsets(1, 1, vec3(1.0, 1.0, 1.0), 0.0, 0.0).is_empty());
    }

    #[test]
    fn locked_scale_follows_the_axis_that_changed_most() {
        let start = vec3(1.0, 2.0, 1.0);
        assert_eq!(uniform_factor(start, vec3(1.0, 3.0, 1.0)), 1.5);
        assert_eq!(uniform_factor(start, vec3(0.5, 2.0, 1.0)), 0.5);
    }

    #[test]
    fn copies_are_numbered_without_nesting() {
        assert_eq!(copy_name("pieza", ["pieza"].into_iter()), "pieza (1)");
        let names = ["pieza", "pieza (1)", "pieza (2)"];
        // Copiar el original o cualquier copia da el siguiente número.
        assert_eq!(copy_name("pieza", names.into_iter()), "pieza (3)");
        assert_eq!(copy_name("pieza (1)", names.into_iter()), "pieza (3)");
        // Paréntesis que no son de copia se conservan (también las mitades de un corte).
        assert_eq!(copy_name("tapa (v2)", ["tapa (v2)"].into_iter()), "tapa (v2) (1)");
        assert_eq!(copy_name("pieza (+)", ["pieza (+)"].into_iter()), "pieza (+) (1)");
    }
}
