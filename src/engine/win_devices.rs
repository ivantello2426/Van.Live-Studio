// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Captura de dispositivos en Windows: pantallas y ventanas (Windows Graphics
//! Capture) y audio (WASAPI vía `cpal`).

use super::audio::{AudioInput, MonitorBuffer, SAMPLE_RATE};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

/// En Windows no hace falta permiso previo del sistema para capturar la pantalla.
pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

// ---------- Enumeración ----------

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

fn monitor_id(m: &Monitor, fallback_index: usize) -> u32 {
    m.index().map(|i| i as u32 + 1).unwrap_or(fallback_index as u32 + 1)
}

pub fn list_shareable() -> ShareableContent {
    let mut out = ShareableContent::default();
    if let Ok(monitors) = Monitor::enumerate() {
        for (ix, m) in monitors.into_iter().enumerate() {
            let id = monitor_id(&m, ix);
            let uuid = m.device_name().unwrap_or_else(|_| format!("display-{id}"));
            let width = m.width().unwrap_or(1920);
            let height = m.height().unwrap_or(1080);
            out.displays.push(DisplayInfo { id, uuid, width, height });
        }
    }
    if let Ok(windows) = Window::enumerate() {
        for w in windows {
            let title = w.title().unwrap_or_default();
            if title.trim().is_empty() {
                continue;
            }
            let width = w.width().unwrap_or(0).max(0) as u32;
            let height = w.height().unwrap_or(0).max(0) as u32;
            if width < 64 || height < 64 {
                continue;
            }
            let app = w.process_name().unwrap_or_else(|_| "Windows".into());
            let id = w.as_raw_hwnd() as usize as u32;
            if id == 0 {
                continue;
            }
            out.windows.push(WindowInfo { id, title, app, width, height });
        }
    }
    out
}

pub fn display_names() -> HashMap<u32, String> {
    let mut map = HashMap::new();
    if let Ok(monitors) = Monitor::enumerate() {
        for (ix, m) in monitors.into_iter().enumerate() {
            let id = monitor_id(&m, ix);
            let name = m
                .name()
                .ok()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| format!("Monitor {id}"));
            map.insert(id, name);
        }
    }
    map
}

pub fn main_display_id() -> u32 {
    Monitor::primary().ok().and_then(|m| m.index().ok()).map(|i| i as u32 + 1).unwrap_or(1)
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    win::camera::list().into_iter().map(|c| DeviceInfo { id: c.id, name: c.name }).collect()
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else { return Vec::new() };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dev in devices {
        let Ok(desc) = dev.description() else { continue };
        let name = desc.name().to_string();
        if !name.is_empty() && seen.insert(name.clone()) {
            out.push(DeviceInfo { id: name.clone(), name });
        }
    }
    out
}

pub fn default_microphone() -> Option<DeviceInfo> {
    let dev = cpal::default_host().default_input_device()?;
    let name = dev.description().ok()?.name().to_string();
    Some(DeviceInfo { id: name.clone(), name })
}

pub fn name_from_unique_id(id: &str) -> Option<String> {
    list_microphones().into_iter().find(|d| d.id == id).map(|d| d.name)
}

// ---------- Captura de pantalla / ventana (WGC) ----------

/// Cuadro capturado en BGRA sin relleno entre filas.
#[derive(Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
    pub source_size: (u32, u32),
    pub generation: u64,
}

pub type FrameCell = Arc<Mutex<Option<CapturedFrame>>>;

/// Máximo ancho capturado antes de entregar al compositor (1080p nativo sin reducir;
/// en pantallas 2K/4K reduce con filtro bilineal para mantener nitidez y fluidez).
const MAX_CAPTURE_WIDTH: u32 = 1920;
/// Permite captura real hasta 60 fps.
const MIN_CAPTURE_INTERVAL: Duration = Duration::from_millis(14);

static CAPTURE_GEN: AtomicU64 = AtomicU64::new(1);

type WgcError = Box<dyn std::error::Error + Send + Sync>;

pub struct CaptureFlags {
    pub slot: FrameCell,
    pub stop: Arc<AtomicBool>,
}

pub struct WgcHandler {
    slot: FrameCell,
    stop: Arc<AtomicBool>,
    last: Option<Instant>,
}

impl GraphicsCaptureApiHandler for WgcHandler {
    type Flags = CaptureFlags;
    type Error = WgcError;

    fn new(context: Context<Self::Flags>) -> Result<Self, WgcError> {
        Ok(Self { slot: context.flags.slot, stop: context.flags.stop, last: None })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<(), WgcError> {
        if self.stop.load(Ordering::Relaxed) {
            control.stop();
            return Ok(());
        }
        if self.last.is_some_and(|last| last.elapsed() < MIN_CAPTURE_INTERVAL) {
            return Ok(());
        }
        self.last = Some(Instant::now());
        let (width, height) = (frame.width(), frame.height());
        if width == 0 || height == 0 {
            return Ok(());
        }
        let mut buffer = frame.buffer()?;
        let pitch = buffer.row_pitch() as usize;
        let raw = buffer.as_raw_buffer();
        let captured = downscale_bgra(raw, width, height, pitch);
        *self.slot.lock() = Some(captured);
        Ok(())
    }
}

fn downscale_bgra(source: &[u8], width: u32, height: u32, pitch: usize) -> CapturedFrame {
    scale_bgra(source, width, height, pitch, MAX_CAPTURE_WIDTH)
}

/// Reduce (nunca amplía) una imagen BGRA a `max_width` de ancho como mucho.
/// Usa copia directa 1:1 si ya cabe (máxima nitidez) o interpolación bilineal si reduce.
pub(super) fn scale_bgra(source: &[u8], width: u32, height: u32, pitch: usize, max_width: u32) -> CapturedFrame {
    if width <= max_width && (width & 1) == 0 && (height & 1) == 0 {
        let row_bytes = width as usize * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        for y in 0..height as usize {
            let src_start = y * pitch;
            let dst_start = y * row_bytes;
            if src_start + row_bytes <= source.len() {
                pixels[dst_start..dst_start + row_bytes].copy_from_slice(&source[src_start..src_start + row_bytes]);
            }
        }
        return CapturedFrame {
            width,
            height,
            pixels: Arc::new(pixels),
            source_size: (width, height),
            generation: CAPTURE_GEN.fetch_add(1, Ordering::Relaxed),
        };
    }

    let out_w = width.min(max_width).max(2) & !1;
    let out_h = ((u64::from(height) * u64::from(out_w) / u64::from(width.max(1))) as u32).max(2) & !1;
    let mut pixels = vec![0u8; out_w as usize * out_h as usize * 4];
    let max_x = (width as usize).saturating_sub(1);
    let max_y = (height as usize).saturating_sub(1);
    let step_x = ((u64::from(width) << 16) / u64::from(out_w)) as usize;
    let step_y = ((u64::from(height) << 16) / u64::from(out_h)) as usize;

    for y in 0..out_h as usize {
        let sy_fp = y * step_y;
        let y0 = (sy_fp >> 16).min(max_y);
        let y1 = (y0 + 1).min(max_y);
        let fy = (sy_fp & 0xFFFF) >> 8;
        let iy = 256 - fy;
        let row0 = y0 * pitch;
        let row1 = y1 * pitch;
        let dst_row = y * out_w as usize * 4;

        for x in 0..out_w as usize {
            let sx_fp = x * step_x;
            let x0 = (sx_fp >> 16).min(max_x);
            let x1 = (x0 + 1).min(max_x);
            let fx = (sx_fp & 0xFFFF) >> 8;
            let ix = 256 - fx;

            let p00 = row0 + x0 * 4;
            let p01 = row0 + x1 * 4;
            let p10 = row1 + x0 * 4;
            let p11 = row1 + x1 * 4;
            let dst_at = dst_row + x * 4;

            if p11 + 4 <= source.len() {
                let w00 = ix * iy;
                let w01 = fx * iy;
                let w10 = ix * fy;
                let w11 = fx * fy;
                for c in 0..3 {
                    let v = usize::from(source[p00 + c]) * w00
                        + usize::from(source[p01 + c]) * w01
                        + usize::from(source[p10 + c]) * w10
                        + usize::from(source[p11 + c]) * w11;
                    pixels[dst_at + c] = ((v + 32768) >> 16) as u8;
                }
                pixels[dst_at + 3] = 255;
            }
        }
    }
    CapturedFrame {
        width: out_w,
        height: out_h,
        pixels: Arc::new(pixels),
        source_size: (width, height),
        generation: CAPTURE_GEN.fetch_add(1, Ordering::Relaxed),
    }
}

pub struct WinCapture {
    stop: Arc<AtomicBool>,
    control: Option<CaptureControl<WgcHandler, WgcError>>,
    pub slot: FrameCell,
}

impl WinCapture {
    pub fn display(display_id: u32, uuid: &str, cursor: bool) -> Result<Self, String> {
        let monitors = Monitor::enumerate().map_err(|e| e.to_string())?;
        let monitor = monitors
            .iter()
            .enumerate()
            .find(|(ix, m)| {
                (!uuid.is_empty() && m.device_name().is_ok_and(|n| n == uuid)) || monitor_id(m, *ix) == display_id
            })
            .map(|(_, m)| *m)
            .or_else(|| Monitor::primary().ok())
            .or_else(|| monitors.into_iter().next())
            .ok_or_else(|| "No hay monitores disponibles".to_string())?;

        let slot = FrameCell::default();
        let stop = Arc::new(AtomicBool::new(false));
        let cursor_mode = if cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
        let settings = Settings::new(
            monitor,
            cursor_mode,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            CaptureFlags { slot: slot.clone(), stop: stop.clone() },
        );
        let control = WgcHandler::start_free_threaded(settings).map_err(|e| e.to_string())?;
        Ok(Self { stop, control: Some(control), slot })
    }

    pub fn window(window_id: u32) -> Result<Self, String> {
        let windows = Window::enumerate().map_err(|e| e.to_string())?;
        let window = windows
            .into_iter()
            .find(|w| (w.as_raw_hwnd() as usize as u32) == window_id)
            .ok_or_else(|| format!("Ventana {window_id} no encontrada"))?;

        let slot = FrameCell::default();
        let stop = Arc::new(AtomicBool::new(false));
        let settings = Settings::new(
            window,
            CursorCaptureSettings::Default,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            CaptureFlags { slot: slot.clone(), stop: stop.clone() },
        );
        let control = WgcHandler::start_free_threaded(settings).map_err(|e| e.to_string())?;
        Ok(Self { stop, control: Some(control), slot })
    }
}

impl Drop for WinCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

// ---------- Cámara web (Media Foundation) ----------

/// Espera máxima entre reintentos cuando la cámara no abre o se desconecta.
const CAMERA_RETRY_MAX: Duration = Duration::from_secs(5);

/// Lee una cámara en su propio hilo y deja el último fotograma en `slot`.
/// Si se desconecta o está ocupada por otra aplicación, reintenta sola.
pub struct CameraCapture {
    cancelled: Arc<AtomicBool>,
    pub slot: FrameCell,
}

impl CameraCapture {
    /// `device_id` vacío usa la primera cámara. `fps` es la fluidez que se busca al elegir el modo.
    pub fn start(device_id: &str, fps: u32) -> Self {
        let slot: FrameCell = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (id, cell, stop) = (device_id.to_string(), slot.clone(), cancelled.clone());
        let spawned = std::thread::Builder::new().name("midulive-camera".into()).spawn(move || run_camera(&id, fps, &cell, &stop));
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de la cámara: {e}");
        }
        Self { cancelled, slot }
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Duerme `total` atendiendo a la cancelación. `false` si se canceló.
fn sleep_unless_cancelled(total: Duration, cancelled: &AtomicBool) -> bool {
    let until = Instant::now() + total;
    while Instant::now() < until {
        if cancelled.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())));
    }
    !cancelled.load(Ordering::Relaxed)
}

fn run_camera(device_id: &str, fps: u32, slot: &FrameCell, cancelled: &AtomicBool) {
    let mut failures = 0u32;
    while !cancelled.load(Ordering::Relaxed) {
        match win::camera::CameraReader::open(device_id, MAX_CAPTURE_WIDTH, fps) {
            Ok(mut reader) => {
                let (w, h) = reader.size();
                log::info!("Cámara abierta: {w}×{h} a {:.0} fps", reader.fps());
                while !cancelled.load(Ordering::Relaxed) {
                    match reader.next_frame() {
                        Ok(frame) => {
                            failures = 0;
                            let pitch = frame.width as usize * 4;
                            *slot.lock() = Some(scale_bgra(&frame.pixels, frame.width, frame.height, pitch, MAX_CAPTURE_WIDTH));
                        }
                        Err(e) => {
                            log::warn!("Cámara: se perdió la señal: {e}");
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                if failures == 0 {
                    log::warn!("No se pudo abrir la cámara: {e}");
                }
            }
        }
        // Sin señal no se deja congelado el último fotograma: se vuelve al recuadro con el nombre.
        *slot.lock() = None;
        failures += 1;
        let wait = Duration::from_secs(u64::from(failures.min(5))).min(CAMERA_RETRY_MAX);
        if !sleep_unless_cancelled(wait, cancelled) {
            return;
        }
    }
}

// ---------- Captura de audio (WASAPI vía cpal) ----------

pub struct WinAudioCapture {
    _stream: cpal::Stream,
    pub device_name: String,
}

impl WinAudioCapture {
    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = if let Some(wanted) = device_id.filter(|s| !s.is_empty()) {
            host.input_devices()
                .ok()
                .and_then(|mut list| {
                    list.find(|d| d.description().ok().is_some_and(|desc| desc.name() == wanted))
                })
                .or_else(|| host.default_input_device())
        } else {
            host.default_input_device()
        }
        .ok_or_else(|| "No hay micrófono disponible".to_string())?;
        let device_name = device.description().ok().map(|d| d.name().to_string()).unwrap_or_default();
        let config = device.default_input_config().map_err(|e| e.to_string())?;
        let stream = build_audio_stream(&device, config, input)?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, device_name })
    }

    pub fn system_audio(input: Arc<AudioInput>) -> Result<Self, String> {
        let host = cpal::default_host();
        // Abrir la salida predeterminada como entrada en WASAPI captura el loopback del sistema.
        let device = host.default_output_device().ok_or_else(|| "No hay salida de audio".to_string())?;
        let device_name = device.description().ok().map(|d| d.name().to_string()).unwrap_or_default();
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let stream = build_audio_stream(&device, config, input)?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, device_name })
    }
}

/// Escucha local: reproduce en la salida predeterminada lo que deja el mezclador
/// en un `MonitorBuffer` (estéreo a 48 kHz), adaptado a la frecuencia del dispositivo.
pub struct WinAudioMonitor {
    _stream: cpal::Stream,
}

impl WinAudioMonitor {
    pub fn start(buffer: Arc<MonitorBuffer>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or_else(|| "No hay salida de audio".to_string())?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        if supported.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!("Formato de salida no admitido: {:?}", supported.sample_format()));
        }
        let config: cpal::StreamConfig = supported.config();
        let channels = usize::from(config.channels.max(1));
        let step = f64::from(SAMPLE_RATE) / f64::from(config.sample_rate.max(1));
        // Colchón antes de empezar a sonar (y tras quedarse sin audio): ~60 ms.
        let prime = SAMPLE_RATE as usize * 60 / 1000 * 2;
        let mut primed = false;
        let (mut phase, mut current, mut next) = (0f64, [0f32; 2], [0f32; 2]);
        let stream = device
            .build_output_stream(
                config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let mut queue = buffer.lock();
                    if !primed && queue.len() >= prime {
                        primed = true;
                    }
                    for frame in data.chunks_mut(channels) {
                        while phase >= 1.0 {
                            current = next;
                            next = match (primed, queue.pop_front(), queue.pop_front()) {
                                (true, Some(l), Some(r)) => [l, r],
                                _ => {
                                    primed = false;
                                    [0.0; 2]
                                }
                            };
                            phase -= 1.0;
                        }
                        let t = phase as f32;
                        let l = current[0] + (next[0] - current[0]) * t;
                        let r = current[1] + (next[1] - current[1]) * t;
                        for (ch, out) in frame.iter_mut().enumerate() {
                            *out = match ch {
                                0 => l,
                                1 => r,
                                _ => 0.0,
                            };
                        }
                        if channels == 1 {
                            frame[0] = (l + r) * 0.5;
                        }
                        phase += step;
                    }
                },
                |err| log::warn!("Escucha (WASAPI): {err}"),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream })
    }
}

fn build_audio_stream(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    input: Arc<AudioInput>,
) -> Result<cpal::Stream, String> {
    let config: cpal::StreamConfig = supported.config();
    let channels = usize::from(config.channels.max(1));
    let rate = config.sample_rate;
    match supported.sample_format() {
        cpal::SampleFormat::F32 => device
            .build_input_stream(
                config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    if rate == SAMPLE_RATE {
                        input.push_interleaved(data, channels, None);
                    } else {
                        let frames = data.len() / channels;
                        input.push_resampled(frames, rate, None, |i| {
                            let l = data[i * channels];
                            let r = if channels > 1 { data[i * channels + 1] } else { l };
                            [l, r]
                        });
                    }
                },
                |err| log::warn!("WASAPI audio error: {err}"),
                None,
            )
            .map_err(|e| e.to_string()),
        cpal::SampleFormat::I16 => device
            .build_input_stream(
                config,
                move |data: &[i16], _: &cpal::InputCallbackInfo| {
                    if rate == SAMPLE_RATE {
                        input.push_i16_interleaved(data, channels, None);
                    } else {
                        let frames = data.len() / channels;
                        input.push_resampled(frames, rate, None, |i| {
                            let l = f32::from(data[i * channels]) / 32768.0;
                            let r = if channels > 1 { f32::from(data[i * channels + 1]) / 32768.0 } else { l };
                            [l, r]
                        });
                    }
                },
                |err| log::warn!("WASAPI audio error: {err}"),
                None,
            )
            .map_err(|e| e.to_string()),
        other => Err(format!("Formato de audio no admitido: {other}")),
    }
}
