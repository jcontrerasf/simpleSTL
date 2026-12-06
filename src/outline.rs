//! Aplanado de contornos con curvas (glifos de fuentes, trazados SVG) en polígonos.

use ttf_parser::OutlineBuilder;

/// Tolerancia al aplanar las curvas, en mm.
pub const TOLERANCE: f64 = 0.01;

/// Junta los contornos que recibe como polígonos cerrados, con las curvas aplanadas.
/// Cada punto `p` queda en `origin + p · scale`, que debe estar en mm.
pub struct Flattener {
    pub scale: f64,
    pub origin: [f64; 2],
    current: Vec<[f64; 2]>,
    pub polygons: Vec<Vec<[f64; 2]>>,
}

impl Flattener {
    pub fn new(scale: f64) -> Self {
        Self { scale, origin: [0.0, 0.0], current: Vec::new(), polygons: Vec::new() }
    }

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

    /// Cierra el contorno en curso (si tiene área posible) y lo agrega a `polygons`.
    pub fn finish(&mut self) {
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
