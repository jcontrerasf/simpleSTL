# Cambios

## [0.6.0] - 2026-12-08

### Nuevo

- **Proyectos editables (`.sstl`):** *Guardar proyecto* (Ctrl+S) guarda la escena
  completa: cada objeto con su malla, posición, rotación, escala, color, opacidad y
  visibilidad, los parámetros de las primitivas (el texto con su fuente, las medidas, el
  SVG) para seguir editándolas, y las reglas. *Abrir* (Ctrl+O) acepta `.sstl` junto a STL
  y SVG; abrir un proyecto se puede deshacer. *Guardar proyecto como…* (Ctrl+Shift+S) en
  el menú ☰. La barra superior muestra el nombre del proyecto y un `•` si hay cambios sin
  guardar.
- **Reglas en partes iguales:** además de *Marcas cada* X mm, una regla se puede
  *Dividir en* N partes iguales, que siguen al largo si cambia. Los dos juegos de marcas
  pueden convivir y los objetos y el plano de corte se enganchan a ambos.

### Corregido

- La app se cerraba al dibujar una regla vista de punta o desde muy lejos.

## [0.5.0] - 2026-12-05

### Nuevo

- **SVG extruido:** *Primitivas* → *Importar SVG…* (o *Abrir* con un `.svg`) convierte
  un dibujo vectorial en un sólido: se unen los rellenos (respetando `nonzero` y
  `evenodd`) y los trazos con su grosor, y el texto del SVG se pasa a curvas. Se editan el
  ancho o el alto (manteniendo la proporción) y la profundidad.
- **Opacidad:** la gota de cada fila de la lista vuelve translúcido un objeto, y
  *Opacidad* en el panel elige el valor para todos los seleccionados. Sirve para ver
  cómo quedan unos objetos dentro de otros antes de una booleana.

## [0.4.0] - 2026-12-02

### Nuevo

- **Texto extruido:** *Primitivas* → *Texto* crea letras sólidas con cualquier fuente
  del sistema o con un archivo `.ttf`/`.otf` descargado (*Cargar fuente…*). Se editan el
  contenido (varias líneas), la fuente y su estilo, la altura de las mayúsculas, la
  profundidad y la alineación. Se puede restar a otra pieza para grabarlo.
- **Paquete .deb** para Debian, Ubuntu y derivadas, además del AppImage y el `.exe`.
- **Selección múltiple:** Ctrl/Shift+clic en el visor o en la lista agrega o quita
  objetos; Ctrl+A selecciona todos; Supr elimina todos los seleccionados.

### Cambios

- **Booleanas más simples:** en vez de elegir A y B en listas, se seleccionan los
  objetos y aparece la sección *Combinar* con *Unir*, *Restar* (la base menos los demás)
  e *Intersecar*, para cualquier cantidad de objetos de una pasada. Al pasar el ratón
  por una operación se ve el resultado antes de aplicarla. Con la herramienta Booleana
  (B) activa, un clic simple agrega o quita objetos.

## [0.3.0] - 2026-10-27

### Nuevo

- **Exportar sección (Corte):** el contorno donde el plano de corte cruza el objeto se
  ve en el visor y se guarda en SVG o DXF (mm, esquina en el origen). Con *Varias
  secciones* se exportan capas paralelas cada N mm, una por archivo. Funciona también
  con mallas abiertas.

### Cambios

- **Interfaz renovada, con el estilo de paint1:** tema oscuro con acento azul, fuente
  Inter e íconos de Phosphor. Una barra superior de lado a lado reúne *Abrir STL…*,
  *Primitivas*, *Deshacer*/*Rehacer*, las herramientas (ahora como íconos, con nombre y
  atajo en el tooltip), *Encuadrar*, *Exportar STL…* y el menú ☰ con el idioma, que
  antes estaba al pie del panel lateral.

## [0.2.0] - 2026-10-01

### Nuevo

- **Interfaz en inglés.** El idioma se detecta del sistema al iniciar (español o inglés)
  y se puede cambiar desde el selector al pie del panel lateral.
- **Escalar (S):**
  - con un manipulador o desde el panel;
  - por porcentaje o por medida objetivo en cada eje;
  - con *Escala uniforme* para escalar los tres ejes por igual;
  - la base queda a la misma altura.

  En las primitivas, la escala pasa a sus dimensiones cuando la forma sigue siendo del
  mismo tipo.
- **Clonar en matriz:** copias en columnas (X) × filas (Y), con hueco independiente en
  X e Y, vista previa de las posiciones y un solo paso de deshacer.
- **Medir (L):** distancia entre dos puntos a lo largo de un eje (el dominante, o el
  fijado con X/Y/Z).
- **Regla (G):** reglas sobre un eje con marcas cada N mm. Al mover un objeto, sus
  bordes, su centro, sus esquinas y sus centros de agujeros se enganchan a las marcas.
  El plano de corte también se engancha.
- **Snap del cursor** al medir y poner reglas: centros de agujeros y arcos, esquinas,
  aristas, superficie y suelo.
- **Primitivas nuevas:**
  - **Tubo**: cilindro con agujero, útil para postes de tornillos;
  - **Caja redondeada**: aristas verticales redondeadas; con el radio máximo es una
    ranura extruida.
- **Ícono nuevo** (cubo y esfera). Aparece también en el `.exe` de Windows y en la
  ventana.

### Cambios

- **Reparar malla** fusiona en un solo sólido las piezas que se tocan o se superponen,
  como los STL exportados como grupo de cuerpos. Antes esos archivos no se podían cortar
  ni usar en booleanas.
- **Mallas con aristas de 4 caras:** ya no se marcan como defectuosas si las caras están
  bien emparejadas (dos sólidos que se tocan por una arista). Manifold las acepta.
- **Barra de herramientas:** está siempre visible. Las herramientas de objeto se
  desactivan sin selección; Medir y Regla funcionan siempre.
- **Clones:** ahora se llaman `nombre (1)`, `nombre (2)`…, igual en todos los idiomas.
  Antes era `nombre (copia1)`.
- **Panel lateral:** al pie indica que todas las medidas están en mm, y la grilla
  muestra su espaciado en mm.

### Correcciones

- Un clic en un menú o una lista desplegable que queda sobre el visor ya no deselecciona
  el objeto. Por eso, por ejemplo, *Clonar en matriz…* se cerraba apenas se abría.
- Con un nombre de objeto largo, el botón **…** quedaba tapado. Ahora el nombre se trunca
  y se ve completo al pasar el mouse.

## [0.1.0] - 2026-09-27

Primera versión:

- visor 3D con cubo de vista y proyección ortogonal;
- objetos STL: abrir, exportar, clonar, renombrar, color y visibilidad;
- Mover, Rotar, Corte, Booleana y Apoyar en cara;
- primitivas paramétricas: cubo, esfera, cilindro y cono;
- deshacer y rehacer;
- reparación de mallas.

[0.2.0]: https://github.com/jcontrerasf/simpleSTL/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/jcontrerasf/simpleSTL/releases/tag/v0.1.0
