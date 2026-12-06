# Arquitectura

simpleSTL es un único binario. three-d pone la ventana, OpenGL y la integración con
egui; Manifold hace la geometría sólida (booleanas, cortes, envolventes,
primitivas).

## Módulos

| Archivo | Responsabilidad |
|---|---|
| `src/main.rs` | Estado de la aplicación (`App`, `SceneObject`), ciclo de dibujo, barra superior y panel lateral |
| `src/mesh.rs` | `MeshData`: malla indexada independiente del renderer. Lectura y escritura de STL, topología, volumen, centroide |
| `src/csg.rs` | Puente con Manifold: booleanas, `split` por plano, envolvente convexa, primitivas |
| `src/primitives.rs` | `Primitive`: parámetros de cubo, esfera, cilindro, cono, tubo, caja redondeada, texto y SVG, y su malla |
| `src/text.rs` | Fuentes del sistema (fontdb) y de archivos, contornos de los glifos (ttf-parser) y su extrusión |
| `src/svg.rs` | Lectura de SVG (usvg): rellenos, trazos y texto como una región plana en mm, y su extrusión |
| `src/outline.rs` | Aplanado de contornos con curvas (glifos, trazados SVG) en polígonos |
| `src/place_on_face.rs` | Caras candidatas para apoyar y la rotación que las deja en el suelo |
| `src/manipulator.rs` | `Pose` y el manipulador 3D (transform-gizmo) alimentado con eventos de three-d |
| `src/camera.rs` | Cámara tornamesa (azimut y elevación), desplazamiento, zoom, encuadre y transiciones animadas |
| `src/viewcube.rs` | Cubo de navegación dibujado con egui |
| `src/toolbar.rs` | `Tool` y sus botones en la barra superior |
| `src/theme.rs` | Aspecto: paleta oscura, fuentes Inter y Phosphor, botones con ícono (igual que en paint1) |
| `src/icons.rs` | Códigos de los íconos de Phosphor |
| `src/snap.rs` | Rasgos de una malla (aristas vivas, esquinas, centros de arcos) y snap del cursor |
| `src/section.rs` | Contorno de la sección por un plano (intersección triángulo–plano), su proyección 2D y escritura en SVG y DXF |
| `src/measure.rs` | Ejes, medición, reglas, enganche a sus marcas y su dibujo sobre el visor |
| `src/history.rs` | `History<T>`: pilas de deshacer y rehacer con límite |
| `src/i18n.rs` | Idioma de la interfaz (español/inglés): detección y `tr(es, en)` |
| `src/repair.rs` | Reparación de mallas: soldadura, duplicados, orientación, agujeros, fusión de piezas |
| `src/ground.rs` | Base translúcida y grilla en z = 0 |

## Modelo de datos

Cada `SceneObject` guarda:

- **`mesh`**: la malla en coordenadas **locales**, centrada en el origen al crearse.
  Es un `Arc<MeshData>` compartido con los clones y con el historial.
- **`pose`**: traslación, rotación (cuaternión) y escala por eje. La escala va en los
  ejes del objeto, antes de rotar: `apply(p) = R·(S∘p) + t`. Como la malla está
  centrada, la traslación es también el centro de rotación y de escala, y por eso el
  manipulador rota y escala el objeto sobre sí mismo. three-d ilumina bien la escala no
  uniforme, porque usa la inversa transpuesta como matriz de normales.
- **`world_bbox`**: la caja envolvente en el mundo, recalculada en `set_pose`.
- **`model`**: la copia en GPU (`Gm<Mesh, PhysicalMaterial>`). La transformación de
  la pose se aplica como matriz de modelo; los vértices no se tocan.
- **`primitive`**: los parámetros, si es una primitiva, para poder regenerarla.

Las operaciones que necesitan coordenadas del mundo (booleanas, cortes, exportar,
apoyar en cara) usan `world_mesh()`, que devuelve la malla ya transformada. El
resultado de una booleana o un corte es una malla nueva con pose sin rotación.

El render usa sombreado plano: `MeshData::to_cpu_mesh` duplica los vértices por
triángulo para que cada uno tenga la normal de su cara. `MeshData` conserva los
vértices compartidos, que Manifold necesita para reconocer una malla cerrada.

## Selección

`App::selected` es el objeto activo, la **base**: el gizmo, las herramientas y el panel
de propiedades actúan sobre él. `App::also` guarda los demás seleccionados (Ctrl/Shift+
clic) en el orden en que se eligieron; `selection()` devuelve la base primero. Ambos se
guardan en `SceneState`, así que deshacer restaura la selección, pero seleccionar no crea
un paso de historial. Toda selección nueva pasa por `select_only`, que vacía `also`.

Las booleanas trabajan sobre la selección completa con `csg::boolean_many` (una sola
llamada a Manifold para N objetos; Restar es la base menos el resto). Al pasar el ratón
por un botón, `request_preview` calcula el resultado en otro hilo y despierta el loop con
un `EventLoopProxy`, igual que `dialog.rs`; `update_previews` lo recoge y crea su modelo.
La vista previa se identifica por la operación y los operandos (índice, puntero de la
malla y pose): si algo cambia, se descarta. Aplicar reutiliza el resultado ya calculado.

## Un cuadro

`window.render_loop` en `main.rs`, en orden:

1. **Viewport**: el visor ocupa lo que dejan libre la barra superior (44 px de alto)
   y el panel lateral (300 px de ancho), ambos de tamaño fijo.
2. **`Manipulator::track_input`**: lee el ratón **antes** de que egui marque
   eventos como consumidos.
3. **`gui.update`**: dibuja la barra superior, el panel lateral, el cubo de vista y el
   manipulador. El cubo y su botón de proyección se registran como zonas bloqueadas.
4. **Aplicar resultados**:
   - la nueva pose del objeto o del plano de corte, según la herramienta;
   - los atajos de teclado;
   - las acciones del cubo de vista.
5. **Clic en la escena**: `consume_events` distingue un clic de un arrastre.
   - Con *Apoyar en cara*, primero se prueba `pick` contra las caras resaltadas.
   - Si no, `pick` contra los objetos visibles decide la selección.
6. **Acciones del panel** (`UiActions`): abrir, exportar, eliminar, clonar,
   primitivas, booleana, corte. Se ejecutan fuera del closure de egui para evitar
   conflictos de préstamos.
7. **Cambios de herramienta o selección**: `on_tool_or_selection_changed` reinicia
   el plano de corte, fija A en la booleana e invalida las caras.
8. **Historial**: si no hay botones del ratón presionados y la escena difiere del
   último estado confirmado, ese estado pasa al historial (`commit_changes`).
9. **Cámara**: órbita, desplazamiento y zoom con los eventos que nadie consumió, y
   avance de las transiciones animadas.
10. **Render**:
   - primero los opacos;
   - después los transparentes (base, plano de corte, caras), que three-d ordena
     por distancia;
   - al final egui.

La ventana solo redibuja cuando hace falta (`wait_next_event`). Un contador de
cuadros extra se renueva con cada evento, mientras dura una animación de cámara y
mientras egui pida repintar (`requested_repaint_last_pass`). Así los menús y
tooltips terminan su animación sin mantener la CPU ocupada en reposo.

## Detalles de implementación

### Manipulador y eventos

`transform-gizmo-egui` trae `GizmoExt::interact`, que registra un widget de egui
bajo el cursor en todo momento. Con eso, three-d vería cada arrastre como uso de la
interfaz y bloquearía la cámara. Por eso `Manipulator` llama directamente a
`Gizmo::update` con la posición y los botones leídos de los eventos de three-d, y
usa egui solo para dibujar. Si un arrastre empieza sobre el gizmo, sus eventos se
marcan como consumidos para que la cámara no los reciba.

`GizmoSetup` define qué asas aparecen:

| Herramienta | Asas |
|---|---|
| Mover | traslación en X/Y/Z globales |
| Rotar | rotación en X/Y/Z globales |
| Corte | traslación en Z **local** (a lo largo de la normal del plano) y rotación en X/Y locales (para inclinarlo) |

El plano de corte también es una `Pose`: su normal es `rotation * Z`.

### Cámara tornamesa

Con un vector "arriba" fijo en +Z, la vista cenital queda indefinida. La cámara
guarda azimut y elevación y calcula "arriba" como la derivada de la dirección
respecto de la elevación. Ese vector sigue definido en los polos, porque lo fija el
azimut. Las vistas del cubo interpolan azimut y elevación por el camino más corto.

### Apoyar en cara

1. **Envolvente convexa** (`csg::convex_hull`): un objeto apoyado toca el suelo con
   su envolvente, así que las caras cóncavas nunca sirven.
2. **Agrupar por plano**: los triángulos de la envolvente con normales a menos de 1°
   y la misma distancia al origen forman una cara. Su área es la suma de las áreas.
3. **Estabilidad**: el centro de masa se obtiene sumando los centroides de los
   tetraedros (origen, a, b, c) ponderados por su volumen con signo. Una cara es
   estable si ese punto, proyectado sobre su plano, cae dentro de ella.
4. **Filtro**: se descartan las caras de menos de 0,5% del área total (el facetado
   de superficies curvas) y se conservan hasta 64.
5. **Rotación** (`placement_rotation`):
   - la más corta que lleva la normal a −Z;
   - si *Alinear* está activo, un giro extra sobre Z hasta que la mayor cara que
     quedó vertical mire a ±X o ±Y;
   - después, una traslación en Z hasta que el punto más bajo quede en 0.

### Deshacer y rehacer

No se instrumenta cada acción. Al final de cada cuadro sin botones del ratón
presionados, `commit_changes` compara la escena con el último estado confirmado
(`SceneState`). Si difiere, guarda el anterior en `History`. Así, cualquier acción
nueva queda cubierta sin código extra, y un arrastre de muchos cuadros es un solo
paso.

- La comparación es barata: por objeto se compara nombre, pose, color, visibilidad y
  parámetros de primitiva, y la malla por identidad del `Arc` (`Arc::ptr_eq`), no por
  contenido. Toda operación que cambia geometría crea un `Arc` nuevo.
- Las instantáneas no copian mallas.
- `restore` reconstruye la lista de objetos y reutiliza el `Gm` de GPU de los que
  conservan el mismo `Arc`. Solo sube de nuevo las mallas que ya no estaban, por
  ejemplo al deshacer un borrado.
- La selección se guarda en la instantánea para restaurarla, pero no cuenta como
  cambio.

### Proyección ortogonal

three-d multiplica la altura de la proyección ortográfica por la distancia entre la
cámara y el objetivo, y la recalcula en cada `set_view`. Con altura `2·tan(fov/2)` el
encuadre coincide con el de la perspectiva, así que zoom, desplazamiento, encuadre y
`pick` no necesitan casos especiales. El plano cercano es negativo para no recortar
lo que queda entre la cámara y el objetivo.

### Reparación de mallas

`repair::repair` aplica, en orden:

1. **Soldar** vértices a menos de `diagonal·1e-6`, con una grilla hash de celdas del
   tamaño de la tolerancia y búsqueda en las 27 celdas vecinas.
2. **Quitar** triángulos con índices repetidos y duplicados. Un par con los mismos
   vértices y orientación opuesta es una aleta interna y se quitan ambos.
3. **Orientar** con un recorrido en anchura por aristas compartidas por exactamente
   dos caras: la vecina debe recorrer la arista común en sentido contrario.
4. **Rellenar**: las aristas de borde (sin su inversa) se encadenan en lazos. Uno de
   3 vértices se cierra con un triángulo y los demás con un abanico desde un vértice
   nuevo en el centroide, recorriendo el borde al revés para quedar consistentes.
5. **Hacia afuera**: por pieza conexa (unión-búsqueda por vértices), si el volumen
   con signo es negativo se invierten todas sus caras.
6. **Fusionar**: si no quedan bordes, `csg::merge_parts` separa la malla en piezas
   con `Manifold::decompose` y las une con `Manifold::batch_union`. Cada pieza es un
   sólido válido aunque juntas se intersequen; unir la malla completa consigo misma,
   en cambio, deja un resultado erróneo. Si Manifold rechaza la malla, este paso se
   omite.

### Snap, medición y reglas

`snap::features` trabaja sobre la malla local y se guarda en `SceneObject::features`
(un `OnceCell`, que se reinicia en `set_local_mesh`):

- **Aristas vivas:** las de borde y las de diedro > 30°.
- **Esquinas:** los vértices de aristas vivas con grado ≠ 2, o donde la dirección gira
  > 30°.
- **Centros:** el grafo de aristas vivas se recorre en cadenas (de esquina a esquina) y
  lazos. En cada uno, un arco se extiende mientras los puntos sigan sobre una
  circunferencia (circuncentro de primero, medio y último; tolerancia del 1 % del
  radio), con tramos de largo parecido y girando. Un lazo que no es una circunferencia
  completa se recorre desde su tramo más largo, para no partir un arco.

`find_snap` proyecta los rasgos con `Camera::pixel_at_position` y elige por prioridad
y radio en píxeles: centro, esquina, arista, superficie de `pick` y suelo. Descarta lo
que queda detrás del punto de `pick`.

El overlay (`draw_overlays`) se dibuja con egui en una capa propia, como el gizmo.

**Enganche al mover:** transform-gizmo aplica *incrementos* a la pose que recibe. Si
se le diera la pose ya enganchada, el objeto se desfasaría del cursor. `App::drag_raw`
guarda la pose cruda que entrega el gizmo, y `gizmo_target` se la devuelve; al objeto
se le aplica la cruda más el desplazamiento de `measure::ruler_snap`. El plano de corte
usa el mismo mecanismo con `measure::plane_snap`: busca dónde cruza el plano cada regla
y lo desplaza a lo largo de su normal hasta la marca más cercana. Solo al desplazarlo, no
al inclinarlo.

**Escala:** `drag_scale` usa el mismo `drag_raw`, porque al corregir la altura de la
base cambia la traslación y movería el origen del gizmo a mitad del arrastre. Con la
proporción bloqueada, `uniform_factor` toma el eje que más cambió. En el punto de
confirmación, `settle_scale` intenta absorber la escala de una primitiva en sus
parámetros (`Primitive::scaled`). Si la forma deja de ser de ese tipo, la pieza pasa a
malla común y conserva la escala en la pose. La tolerancia son
10 puntos de pantalla, convertidos a unidades del mundo con `world_per_pixel`.

### Booleanas y cortes

`csg.rs` convierte `MeshData` a `Manifold` en f64. Manifold rechaza las mallas que
no son cerradas, y la interfaz lo anticipa con `MeshData::topology`: cada arista
dirigida debe aparecer tantas veces como su inversa. Lo normal es una vez cada una;
dos y dos corresponde a dos sólidos que se tocan por una arista, que Manifold acepta
emparejando las caras. `split` recibe cualquier
normal, así que los cortes inclinados no necesitan código especial.

## Compilación de Manifold

`manifold-csg-sys` compila Manifold ejecutando `cmake --build --parallel` sin
número, lo que equivale a `make -j` sin límite. En un equipo con 8 GB eso agotó la
memoria. `scripts/build-manifold.sh` compila la versión que espera el crate
(v3.5.3), estática, sin TBB y con `-j2`, en `third_party/manifold-lib`.
`.cargo/config.toml` apunta allí con `MANIFOLD_CSG_LIB_DIR` y
`MANIFOLD_CSG_LIB_KIND=static`.

Al actualizar `manifold3d` hay que revisar `MANIFOLD_VERSION` en el `build.rs` de
`manifold-csg-sys` y ajustar `MANIFOLD_REF` en el script.

## Íconos

`packaging/simplestl.svg` es el original. `scripts/build-icons.sh` (Inkscape e
ImageMagick) genera a partir de él:

- **`packaging/simplestl.ico`** (16 a 256 px): `build.rs` lo incrusta en el `.exe` al
  compilar en Windows, con `winresource`.
- **`packaging/simplestl-64.png`**: el ícono de la ventana. `window_icon` en `main.rs`
  lo decodifica con `png`. Por eso la ventana se crea con winit directamente y se
  entrega a three-d con `Window::from_winit_window`: `WindowSettings` no admite ícono.
  En Wayland no se usa; el escritorio toma el del `.desktop`.

El AppImage usa el SVG directamente. Tras editar el SVG hay que volver a ejecutar el
script y confirmar los archivos generados.
