//! Icône du programme : une photo (montagnes et soleil sur un ciel bleu, dans un cadre sombre),
//! dessinée à la taille voulue plutôt que lue d'un fichier. Sert à la fenêtre et, à la
//! compilation pour Windows (`build.rs`), au fichier de l'exécutable.

/// Formes, de la plus basse à la plus haute, sur une grille de 64 × 64.
const SHAPES: [(Shape, [u8; 3]); 5] = [
    (Shape::RoundRect(4.0, 8.0, 60.0, 56.0, 6.0), FRAME),
    (Shape::RoundRect(8.0, 12.0, 56.0, 52.0, 0.0), SKY),
    // Soleil : carré aux coins arrondis de la moitié de son côté.
    (Shape::RoundRect(38.0, 17.0, 48.0, 27.0, 5.0), SUN),
    (Shape::Triangle([(23.0, 25.0), (40.0, 52.0), (8.0, 52.0)]), MOUNTAIN),
    (Shape::Triangle([(41.0, 32.0), (56.0, 52.0), (26.0, 52.0)]), HILL),
];
const GRID: f32 = 64.0;
const FRAME: [u8; 3] = [0x3a, 0x3f, 0x47];
const SKY: [u8; 3] = [0x2f, 0x80, 0xed];
const SUN: [u8; 3] = [0xff, 0xc8, 0x3d];
const MOUNTAIN: [u8; 3] = [0x2e, 0x7d, 0x32];
const HILL: [u8; 3] = [0x66, 0xbb, 0x6a];

enum Shape {
    /// Gauche, haut, droite, bas, rayon des coins.
    RoundRect(f32, f32, f32, f32, f32),
    /// Sommets.
    Triangle([(f32, f32); 3]),
}

impl Shape {
    fn contains(&self, x: f32, y: f32) -> bool {
        match *self {
            Shape::RoundRect(left, top, right, bottom, radius) => {
                // Distance au rectangle intérieur, réduit du rayon : nulle dedans.
                let dx = x - x.clamp(left + radius, right - radius);
                let dy = y - y.clamp(top + radius, bottom - radius);
                (left..right).contains(&x) && (top..bottom).contains(&y) && dx * dx + dy * dy <= radius * radius
            }
            Shape::Triangle([a, b, c]) => {
                // Du même côté des trois arêtes, quel que soit le sens des sommets.
                let side = |(x1, y1): (f32, f32), (x2, y2): (f32, f32)| (x2 - x1) * (y - y1) - (y2 - y1) * (x - x1);
                let sides = [side(a, b), side(b, c), side(c, a)];
                sides.iter().all(|s| *s >= 0.0) || sides.iter().all(|s| *s <= 0.0)
            }
        }
    }
}

/// Points mesurés par pixel et par côté : bords lissés aux petites tailles.
const SAMPLES: usize = 4;

/// Image carrée de `size` pixels, en RGBA (alpha non prémultiplié).
pub fn rgba(size: usize) -> Vec<u8> {
    let mut image = Vec::with_capacity(size * size * 4);
    for row in 0..size {
        for col in 0..size {
            // Somme des couleurs des points couverts, et leur nombre.
            let (mut sum, mut covered) = ([0u32; 3], 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let at = |pixel: usize, sample: usize| {
                        (pixel as f32 + (sample as f32 + 0.5) / SAMPLES as f32) * GRID / size as f32
                    };
                    let (x, y) = (at(col, sx), at(row, sy));
                    if let Some((_, color)) = SHAPES.iter().rev().find(|(shape, _)| shape.contains(x, y)) {
                        for (s, c) in sum.iter_mut().zip(color) {
                            *s += u32::from(*c);
                        }
                        covered += 1;
                    }
                }
            }
            let average = |s: u32| s.checked_div(covered).unwrap_or(0) as u8;
            let alpha = covered * 255 / (SAMPLES * SAMPLES) as u32;
            image.extend([average(sum[0]), average(sum[1]), average(sum[2]), alpha as u8]);
        }
    }
    image
}

#[cfg(test)]
mod tests {
    #[test]
    fn rgba() {
        let image = super::rgba(64);
        let pixel = |x: usize, y: usize| &image[(y * 64 + x) * 4..][..4];
        assert_eq!(image.len(), 64 * 64 * 4);
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(5, 30), [0x3a, 0x3f, 0x47, 0xff]);
        assert_eq!(pixel(12, 15), [0x2f, 0x80, 0xed, 0xff]);
        assert_eq!(pixel(42, 21), [0xff, 0xc8, 0x3d, 0xff]);
        assert_eq!(pixel(20, 45), [0x2e, 0x7d, 0x32, 0xff]);
        assert_eq!(pixel(41, 48), [0x66, 0xbb, 0x6a, 0xff]);
        assert_eq!(super::rgba(16).len(), 16 * 16 * 4);
    }
}
