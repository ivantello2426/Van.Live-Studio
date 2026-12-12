// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Captura de un monitor con Windows Graphics Capture, compuesta en dos
//! lienzos: horizontal y vertical (9:16).

use super::overlay::{Corner, Logo};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};

/// Ancho máximo del lienzo horizontal: reducir en CPU 4K a tamaño completo no compensa.
const HORIZONTAL_WIDTH: u32 = 1280;
const VERTICAL_SIZE: (u32, u32) = (720, 1280);
/// Unos 30 cuadros por segundo.
const FRAME_INTERVAL: Duration = Duration::from_millis(33);

type Error = Box<dyn std::error::Error + Send + Sync>;

/// El cuadro más reciente de un lienzo, que la emisión lee a su propio ritmo.
pub type Latest = Arc<Mutex<Option<Arc<Preview>>>>;

/// Logo elegido y su esquina.
pub type Overlay = Option<(Arc<Logo>, Corner)>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Canvas {
    Horizontal,
    Vertical,
}

/// Un valor por lienzo, en el orden de [`Canvas`].
pub type PerCanvas<T> = [T; 2];

/// Compone los dos lienzos a partir de la pantalla.
struct Scene {
    sender: async_channel::Sender<PerCanvas<Arc<Preview>>>,
    latest: PerCanvas<Latest>,
    /// El vertical recorta la pantalla para llenarlo; si no, la muestra entera.
    crop_vertical: AtomicBool,
    /// Última pantalla sin logo y el logo: permiten recomponer si cambia el
    /// logo aunque la pantalla esté quieta.
    state: Mutex<(Option<PerCanvas<Arc<Preview>>>, Overlay)>,
}

impl Scene {
    fn update(&self, change: impl FnOnce(&mut Option<PerCanvas<Arc<Preview>>>, &mut Overlay)) {
        // El cerrojo se mantiene al publicar para que no se cruce un cuadro viejo.
        let mut state = self.state.lock();
        let (screen, overlay) = &mut *state;
        change(screen, overlay);
        let Some(screen) = screen else { return };
        let frames = screen.each_ref().map(|screen| match overlay {
            Some((logo, corner)) => {
                let mut composed = Preview::clone(screen);
                logo.draw(&mut composed.pixels, (composed.width, composed.height), *corner);
                Arc::new(composed)
            }
            None => screen.clone(),
        });
        for (latest, frame) in self.latest.iter().zip(&frames) {
            *latest.lock() = Some(frame.clone());
        }
        // Si la interfaz aún no ha recogido el anterior, no se le encola otro.
        let _ = self.sender.force_send(frames);
    }
}

/// Un cuadro ya reducido, en BGRA y sin relleno entre filas.
#[derive(Clone)]
pub struct Preview {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// Tamaño real de lo capturado.
    pub source: (u32, u32),
}

/// La pantalla tal como llega; `pitch` es el ancho en bytes de cada fila.
#[derive(Clone, Copy)]
struct Screen<'a> {
    pixels: &'a [u8],
    width: u32,
    height: u32,
    pitch: usize,
}

impl Screen<'_> {
    /// Copia el rectángulo `from` (x, y, ancho, alto) escalado al rectángulo
    /// `to` de un lienzo de `canvas` píxeles de ancho (vecino más cercano).
    fn blit(&self, from: (u32, u32, u32, u32), to: (u32, u32, u32, u32), out: &mut [u8], canvas: u32) {
        let (from_x, from_y, from_width, from_height) = from;
        let (to_x, to_y, to_width, to_height) = to;
        for y in 0..to_height {
            let source_y = from_y + (u64::from(y) * u64::from(from_height) / u64::from(to_height)) as u32;
            let row = source_y as usize * self.pitch;
            let mut target = (((to_y + y) * canvas + to_x) * 4) as usize;
            for x in 0..to_width {
                let source_x = from_x + (u64::from(x) * u64::from(from_width) / u64::from(to_width)) as u32;
                let at = row + source_x as usize * 4;
                out[target..target + 4].copy_from_slice(&self.pixels[at..at + 4]);
                target += 4;
            }
        }
    }

    fn preview(&self, (width, height): (u32, u32), pixels: Vec<u8>) -> Preview {
        Preview { width, height, pixels, source: (self.width, self.height) }
    }

    fn horizontal(&self) -> Preview {
        // H.264 4:2:0 exige medidas pares.
        let width = self.width.min(HORIZONTAL_WIDTH) & !1;
        let height = (u64::from(self.height) * u64::from(width) / u64::from(self.width.max(1))) as u32 & !1;
        let mut pixels = vec![0; width as usize * height as usize * 4];
        self.blit((0, 0, self.width, self.height), (0, 0, width, height), &mut pixels, width);
        self.preview((width, height), pixels)
    }

    fn vertical(&self, crop: bool) -> Preview {
        let (width, height) = VERTICAL_SIZE;
        // Negro opaco donde no llegue la pantalla.
        let mut pixels = [0, 0, 0, 255].repeat((width * height) as usize);
        let (from, to) = if crop {
            // El mayor recorte 9:16 centrado.
            let crop_width = self.width.min((u64::from(self.height) * 9 / 16) as u32);
            let crop_height = self.height.min((u64::from(self.width) * 16 / 9) as u32);
            let from = ((self.width - crop_width) / 2, (self.height - crop_height) / 2, crop_width, crop_height);
            (from, (0, 0, width, height))
        } else {
            // La pantalla entera, ajustada y centrada.
            let fit_height = (u64::from(self.height) * u64::from(width) / u64::from(self.width.max(1))) as u32;
            let (fit_width, fit_height) = if fit_height <= height {
                (width, fit_height)
            } else {
                ((u64::from(self.width) * u64::from(height) / u64::from(self.height.max(1))) as u32, height)
            };
            let to = ((width - fit_width) / 2, (height - fit_height) / 2, fit_width, fit_height);
            ((0, 0, self.width, self.height), to)
        };
        self.blit(from, to, &mut pixels, width);
        self.preview(VERTICAL_SIZE, pixels)
    }
}

pub struct Handler {
    scene: Arc<Scene>,
    last: Option<Instant>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Arc<SceneHandle>;
    type Error = Error;

    fn new(context: Context<Self::Flags>) -> Result<Self, Error> {
        Ok(Self { scene: context.flags.0.clone(), last: None })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<(), Error> {
        if self.scene.sender.is_closed() {
            control.stop();
            return Ok(());
        }
        if self.last.is_some_and(|last| last.elapsed() < FRAME_INTERVAL) {
            return Ok(());
        }
        self.last = Some(Instant::now());
        let (width, height) = (frame.width(), frame.height());
        let mut buffer = frame.buffer()?;
        let pitch = buffer.row_pitch() as usize;
        let screen = Screen { pixels: buffer.as_raw_buffer(), width, height, pitch };
        let crop = self.scene.crop_vertical.load(Ordering::Relaxed);
        let frames = [Arc::new(screen.horizontal()), Arc::new(screen.vertical(crop))];
        self.scene.update(|last, _| *last = Some(frames));
        Ok(())
    }
}

/// Una captura en marcha; se detiene al soltarla.
pub struct Capture {
    control: Option<CaptureControl<Handler, Error>>,
    scene: Arc<Scene>,
}

/// Envoltorio público de la escena para el tipo de `Flags`.
pub struct SceneHandle(Arc<Scene>);

impl Capture {
    pub fn start(
        monitor: Monitor,
        overlay: Overlay,
        crop_vertical: bool,
    ) -> Result<(Self, async_channel::Receiver<PerCanvas<Arc<Preview>>>, PerCanvas<Latest>), String> {
        let (sender, receiver) = async_channel::bounded(1);
        let latest = PerCanvas::<Latest>::default();
        let scene = Arc::new(Scene {
            sender,
            latest: latest.clone(),
            crop_vertical: AtomicBool::new(crop_vertical),
            state: Mutex::new((None, overlay)),
        });
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::Default,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Arc::new(SceneHandle(scene.clone())),
        );
        let control = Handler::start_free_threaded(settings).map_err(|error| error.to_string())?;
        Ok((Self { control: Some(control), scene }, receiver, latest))
    }

    pub fn set_overlay(&self, overlay: Overlay) {
        self.scene.update(|_, current| *current = overlay);
    }

    /// Se aplica a partir del siguiente cuadro de la pantalla.
    pub fn set_crop_vertical(&self, crop: bool) {
        self.scene.crop_vertical.store(crop, Ordering::Relaxed);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            if let Err(error) = control.stop() {
                eprintln!("No se pudo detener la captura: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_skips_row_padding() {
        // 2×2 con 4 bytes de relleno por fila.
        let pixels = [1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0, 3, 3, 3, 3, 4, 4, 4, 4, 0, 0, 0, 0];
        let preview = Screen { pixels: &pixels, width: 2, height: 2, pitch: 12 }.horizontal();
        assert_eq!(preview.pixels, [1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]);
    }

    #[test]
    fn vertical_crops_the_centre_or_fits_the_whole_screen() {
        // Pantalla apaisada: blanca en el centro y gris a los lados.
        let (width, height) = (320u32, 180u32);
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|i| if (100..220).contains(&(i % width)) { [255; 4] } else { [90; 4] })
            .collect();
        let screen = Screen { pixels: &pixels, width, height, pitch: width as usize * 4 };
        let at = |preview: &Preview, x: u32, y: u32| preview.pixels[((y * preview.width + x) * 4) as usize];

        let cropped = screen.vertical(true);
        assert_eq!((cropped.width, cropped.height), VERTICAL_SIZE);
        assert_eq!([at(&cropped, 0, 0), at(&cropped, 719, 1279)], [255, 255], "sólo el centro");

        let fitted = screen.vertical(false);
        assert_eq!([at(&fitted, 0, 0), at(&fitted, 360, 640), at(&fitted, 0, 640)], [0, 255, 90]);
    }

    /// Necesita un escritorio real: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn captures_primary_monitor() {
        let (_capture, frames, _) = Capture::start(Monitor::primary().unwrap(), None, true).unwrap();
        for preview in frames.recv_blocking().unwrap() {
            println!("origen {:?}, lienzo {}×{}", preview.source, preview.width, preview.height);
            assert_eq!(preview.pixels.len(), (preview.width * preview.height * 4) as usize);
        }
    }
}
