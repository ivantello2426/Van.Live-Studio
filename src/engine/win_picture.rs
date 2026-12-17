//! Imágenes propias de los cintillos (logo, foto o fondo): se cargan una vez,
//! sin sus bordes transparentes, y se guardan reducidas al tamaño al que salen.

use image::imageops::{self, FilterType};
use image::{ImageReader, RgbaImage};
use std::collections::HashMap;
use std::sync::Arc;

/// Lado mayor que se guarda de cada archivo.
const MAX_SIDE: u32 = 2560;
/// Tamaños guardados antes de vaciar la caché (al redimensionar se piden muchos).
const MAX_CACHED: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fit {
    /// Cabe entera, sin deformarse.
    Contain,
    /// Llena el hueco; lo que sobra se recorta.
    Cover,
    /// Se estira hasta llenarlo.
    Stretch,
}

/// Imagen lista para pintar: BGRA con el color ya multiplicado por su alfa.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

struct Original {
    image: RgbaImage,
    opaque: bool,
}

#[derive(Default)]
pub struct Pictures {
    originals: HashMap<String, Option<Arc<Original>>>,
    sized: HashMap<(String, u32, u32, Fit), Arc<Picture>>,
}

/// Abre un PNG o JPG (por su contenido, no por la extensión), sin los bordes
/// transparentes: muchos cintillos vienen en un lienzo de 1920×1080 casi vacío.
fn open(path: &str) -> Option<Original> {
    let mut image = ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.to_rgba8();
    let (w, h) = image.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    let mut opaque = true;
    for (x, y, px) in image.enumerate_pixels() {
        opaque &= px[3] == 255;
        if px[3] > 8 {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    if (x0, y0, x1, y1) != (0, 0, w, h) {
        image = imageops::crop_imm(&image, x0, y0, x1 - x0, y1 - y0).to_image();
    }
    // Multiplicar antes de reducir evita un halo del color oculto tras lo transparente.
    for px in image.pixels_mut() {
        let a = u32::from(px[3]);
        for c in 0..3 {
            px[c] = ((u32::from(px[c]) * a + 127) / 255) as u8;
        }
    }
    let (w, h) = image.dimensions();
    let scale = MAX_SIDE as f32 / w.max(h) as f32;
    if scale < 1.0 {
        image = imageops::resize(&image, scaled(w, scale), scaled(h, scale), FilterType::Triangle);
    }
    Some(Original { image, opaque })
}

fn scaled(side: u32, scale: f32) -> u32 {
    ((side as f32 * scale).round() as u32).max(1)
}

/// Tamaño de la imagen sin sus bordes transparentes; `None` si no se puede leer.
pub fn picture_size(path: &str) -> Option<(u32, u32)> {
    open(path).map(|o| o.image.dimensions())
}

impl Pictures {
    fn original(&mut self, path: &str) -> Option<Arc<Original>> {
        if path.is_empty() {
            return None;
        }
        self.originals
            .entry(path.to_string())
            .or_insert_with(|| {
                let opened = open(path).map(Arc::new);
                if opened.is_none() {
                    log::warn!("No se pudo leer la imagen del cintillo: {path}");
                }
                opened
            })
            .clone()
    }

    /// Si la imagen no tiene transparencia (una foto, no un logo recortado).
    pub fn is_opaque(&mut self, path: &str) -> bool {
        self.original(path).is_some_and(|o| o.opaque)
    }

    /// La imagen a la medida de un hueco de `w × h` píxeles.
    pub fn get(&mut self, path: &str, w: f32, h: f32, fit: Fit) -> Option<Arc<Picture>> {
        let (w, h) = (w.round().clamp(1.0, 8192.0) as u32, h.round().clamp(1.0, 8192.0) as u32);
        let key = (path.to_string(), w, h, fit);
        if let Some(picture) = self.sized.get(&key) {
            return Some(picture.clone());
        }
        let original = self.original(path)?;
        let (iw, ih) = original.image.dimensions();
        let (fx, fy) = (w as f32 / iw as f32, h as f32 / ih as f32);
        let mut image = match fit {
            Fit::Stretch => imageops::resize(&original.image, w, h, FilterType::Triangle),
            Fit::Contain => {
                let scale = fx.min(fy);
                imageops::resize(&original.image, scaled(iw, scale).min(w), scaled(ih, scale).min(h), FilterType::Triangle)
            }
            Fit::Cover => {
                let scale = fx.max(fy);
                let (cw, ch) = (scaled(w, 1.0 / scale).min(iw), scaled(h, 1.0 / scale).min(ih));
                let part = imageops::crop_imm(&original.image, (iw - cw) / 2, (ih - ch) / 2, cw, ch);
                imageops::resize(&*part, w, h, FilterType::Triangle)
            }
        };
        image.pixels_mut().for_each(|px| px.0.swap(0, 2));
        let picture = Arc::new(Picture { width: image.width(), height: image.height(), pixels: image.into_raw() });
        if self.sized.len() >= MAX_CACHED {
            self.sized.clear();
        }
        self.sized.insert(key, picture.clone());
        Some(picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// Guarda una imagen de prueba y la borra al terminar.
    struct File(std::path::PathBuf);
    impl File {
        fn new(name: &str, image: &RgbaImage) -> Self {
            let path = std::env::temp_dir().join(format!("vanlive-{}-{name}.png", std::process::id()));
            image.save(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }
    impl Drop for File {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn transparent_borders_are_trimmed() {
        let mut image = RgbaImage::from_pixel(192, 108, Rgba([255, 0, 0, 0]));
        for (x, y) in (10..110).flat_map(|x| (80..100).map(move |y| (x, y))) {
            image.put_pixel(x, y, Rgba([0, 200, 0, 255]));
        }
        let file = File::new("bordes", &image);
        assert_eq!(picture_size(file.path()), Some((100, 20)));
        let mut pictures = Pictures::default();
        assert!(!pictures.is_opaque(file.path()));
        let small = pictures.get(file.path(), 50.0, 50.0, Fit::Contain).unwrap();
        assert_eq!((small.width, small.height), (50, 10), "sin deformarse");
        assert!(small.pixels.chunks_exact(4).all(|px| px[2] == 0), "sin halo del rojo transparente");
        let wide = pictures.get(file.path(), 30.0, 40.0, Fit::Stretch).unwrap();
        assert_eq!((wide.width, wide.height), (30, 40));
        let cover = pictures.get(file.path(), 30.0, 30.0, Fit::Cover).unwrap();
        assert_eq!((cover.width, cover.height), (30, 30));
    }

    #[test]
    fn unreadable_or_empty_images_are_ignored() {
        let file = File::new("vacia", &RgbaImage::new(20, 20));
        assert_eq!(picture_size(file.path()), None, "toda transparente");
        assert_eq!(picture_size("no-existe.png"), None);
        assert!(Pictures::default().get("", 10.0, 10.0, Fit::Contain).is_none());
    }
}
