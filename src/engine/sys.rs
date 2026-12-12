//! Utilidades comunes de tiempo y buffers de imagen.

#[cfg(target_os = "macos")]
pub use platform::cf::{as_cfdict, dict, set_bool};
#[cfg(target_os = "macos")]
pub use platform::cv::{BufferPool, ColorMatrix, PixelBuffer};

/// Cuadro BGRA en memoria compartida para vista previa y composición en Windows.
#[cfg(not(target_os = "macos"))]
#[derive(Clone)]
pub struct PixelBuffer {
    pub width: u32,
    pub height: u32,
    /// BGRA premultiplicado / recto sin relleno entre filas (`width * height * 4`).
    pub pixels: std::sync::Arc<Vec<u8>>,
    /// Identificador único de versión para evitar recrear `RenderImage` si el cuadro no cambió.
    pub generation: u64,
}

#[cfg(not(target_os = "macos"))]
impl PixelBuffer {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            width,
            height,
            pixels: std::sync::Arc::new(pixels),
            generation: GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
}

/// Rejilla común de presentación. Calcula cada límite desde el origen para que
/// 60 fotogramas duren exactamente un segundo, también tras horas de emisión.
pub fn video_ticks(at: std::time::Instant, fps: u32) -> (u64, std::time::Instant, std::time::Instant) {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = *ORIGIN.get_or_init(|| at);
    let fps = u128::from(fps.max(1));
    let index = at.saturating_duration_since(origin).as_nanos() * fps / 1_000_000_000;
    let boundary = |i: u128| origin + Duration::from_nanos((i * 1_000_000_000).div_ceil(fps) as u64);
    (index as u64, boundary(index), boundary(index + 1))
}

/// Tiempo monotónico en nanosegundos.
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// ¿La imagen es negra (o casi)? Muestrea una rejilla de 48×27 puntos del plano
/// de luma (NV12) o de los colores (BGRA): barato, sólo para avisos.
#[cfg(target_os = "macos")]
pub fn is_black(frame: &PixelBuffer) -> bool {
    use objc2_core_video::kCVPixelFormatType_32BGRA;
    let (w, h) = (frame.width(), frame.height());
    if w == 0 || h == 0 {
        return false;
    }
    let planar = frame.is_planar();
    if !planar && frame.pixel_format() != kCVPixelFormatType_32BGRA {
        return false;
    }
    let Some(lock) = frame.lock_read() else { return false };
    let Some(plane) = lock.plane(0) else { return false };
    let bytes_per_pixel = if planar { 1 } else { 4 };
    for gy in 0..27 {
        let y = (gy * 2 + 1) * h / 54;
        for gx in 0..48 {
            let x = (gx * 2 + 1) * w / 96;
            let at = y * plane.stride + x * bytes_per_pixel;
            let value = if planar {
                plane.data.get(at).copied()
            } else {
                plane.data.get(at..at + 3).map(|px| px[0].max(px[1]).max(px[2]))
            };
            let Some(value) = value else { return false };
            // Negro en rango vídeo es 16; se deja margen para el ruido.
            if value > 30 {
                return false;
            }
        }
    }
    true
}

#[cfg(not(target_os = "macos"))]
pub fn is_black(frame: &PixelBuffer) -> bool {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 || frame.pixels.len() < w * h * 4 {
        return false;
    }
    let stride = w * 4;
    for gy in 0..27 {
        let y = (gy * 2 + 1) * h / 54;
        for gx in 0..48 {
            let x = (gx * 2 + 1) * w / 96;
            let at = y * stride + x * 4;
            let value = frame.pixels[at].max(frame.pixels[at + 1]).max(frame.pixels[at + 2]);
            if value > 30 {
                return false;
            }
        }
    }
    true
}
