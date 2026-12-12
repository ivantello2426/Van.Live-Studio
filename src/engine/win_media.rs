// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Fuente de vídeo en Windows: decodifica un archivo con Media Foundation en su
//! propio hilo y publica cada fotograma a su hora. El audio entra en el
//! mezclador como una entrada más, al mismo reloj que la imagen.

use super::audio::{AudioInput, Mixer, SAMPLE_RATE};
use super::devices::{FrameCell, scale_bgra};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use win::video::{AudioChunk, VideoFrame, VideoReader};

/// El audio se entrega con este adelanto; el mezclador lo coloca a su hora.
const AUDIO_LEAD: Duration = Duration::from_millis(110);
/// Un fotograma que llega con más retraso se salta (si no se lleva saltando un rato).
const MAX_LATE: Duration = Duration::from_millis(100);
const MAX_SKIPPED: u32 = 5;
/// Espera máxima entre vueltas del bucle (para atender a la cancelación).
const MAX_WAIT: Duration = Duration::from_millis(20);
/// Ancho máximo de la imagen guardada (como el lienzo a 1080p).
const MAX_WIDTH: u32 = 1920;

/// Ajustes que cambian sin reiniciar la reproducción.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

/// Reproduce mientras existe; al soltarlo se detiene.
pub struct VideoPlayer {
    cancelled: Arc<AtomicBool>,
    pub control: Arc<VideoControl>,
    pub slot: FrameCell,
}

impl VideoPlayer {
    pub fn start(path: &str, mixer: &Mixer, looping: bool, muted: bool) -> Self {
        let control = Arc::new(VideoControl { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(looping) });
        control.audio.set_muted(muted);
        mixer.add_input(&control.audio);
        let slot: FrameCell = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (path, stop, ctl, cell) = (path.to_string(), cancelled.clone(), control.clone(), slot.clone());
        let spawned = std::thread::Builder::new().name("midulive-video".into()).spawn(move || play(&path, &cell, &ctl, &stop));
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de vídeo: {e}");
        }
        Self { cancelled, control, slot }
    }

    pub fn set_options(&self, looping: bool, muted: bool) {
        self.control.looping.store(looping, Ordering::Relaxed);
        self.control.audio.set_muted(muted);
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.control.audio.clear();
    }
}

/// Espera `wait` atendiendo a la cancelación. `false` si se canceló.
fn wait(wait: Duration, cancelled: &AtomicBool) -> bool {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if cancelled.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(MAX_WAIT.min(until.saturating_duration_since(Instant::now())));
    }
    !cancelled.load(Ordering::Relaxed)
}

fn play(path: &str, slot: &FrameCell, control: &VideoControl, cancelled: &AtomicBool) {
    if path.is_empty() {
        return;
    }
    let mut failures = 0u32;
    let mut origin = Instant::now();
    while !cancelled.load(Ordering::Relaxed) {
        // Un disco externo sin montar no deja la fuente vacía para siempre.
        if !std::path::Path::new(path).is_file() {
            if failures == 0 {
                log::warn!("Vídeo no encontrado: {path}; se esperará a que aparezca");
            }
            failures += 1;
            if !wait(Duration::from_secs(2), cancelled) {
                return;
            }
            origin = Instant::now();
            continue;
        }
        let length = match VideoReader::open(path) {
            Ok(reader) => run_pass(reader, origin, slot, control, cancelled),
            Err(e) => {
                if failures == 0 {
                    log::warn!("No se pudo abrir el vídeo {path}: {e}");
                }
                None
            }
        };
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        let Some(length) = length else {
            // Se reintenta cada vez más espaciado (hasta 30 s).
            failures += 1;
            if !wait(Duration::from_secs((1u64 << failures.min(5)).min(30)), cancelled) {
                return;
            }
            origin = Instant::now();
            continue;
        };
        failures = 0;
        // Sin bucle: se queda el último fotograma hasta que se active o se quite la fuente.
        let paused = !control.looping.load(Ordering::Relaxed);
        while !control.looping.load(Ordering::Relaxed) {
            if !wait(Duration::from_millis(50), cancelled) {
                return;
            }
        }
        // La vuelta empieza justo donde acaba la anterior; si ya vamos tarde, desde ahora.
        let next = origin + length;
        let now = Instant::now();
        origin = if paused || length.is_zero() || now.saturating_duration_since(next) > Duration::from_millis(250) {
            now
        } else {
            next
        };
    }
}

fn ticks(t: i64) -> Duration {
    Duration::from_nanos(t.max(0) as u64 * 100)
}

/// Una pasada por el archivo desde `origin`. Devuelve su duración, o `None` si
/// no salió ni imagen ni audio.
fn run_pass(mut reader: VideoReader, origin: Instant, slot: &FrameCell, control: &VideoControl, cancelled: &AtomicBool) -> Option<Duration> {
    let read_video = |reader: &mut VideoReader| match reader.next_video() {
        Ok(frame) => frame,
        Err(e) => {
            log::warn!("Vídeo: error al decodificar la imagen: {e}");
            None
        }
    };
    let read_audio = |reader: &mut VideoReader| match reader.next_audio() {
        Ok(chunk) => chunk,
        Err(e) => {
            log::warn!("Vídeo: error al decodificar el audio: {e}");
            None
        }
    };
    let mut video: Option<VideoFrame> = read_video(&mut reader);
    let mut audio: Option<AudioChunk> = read_audio(&mut reader);
    // Algunos archivos no empiezan en 0: la pasada cuenta desde la primera muestra.
    let base = match (&video, &audio) {
        (Some(v), Some(a)) => v.time.min(a.time),
        (Some(v), None) => v.time,
        (None, Some(a)) => a.time,
        (None, None) => return None,
    };
    let mut end = Duration::ZERO;
    let mut frame_step = Duration::from_millis(33);
    let mut last_video: Option<Duration> = None;
    let mut skipped = 0u32;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Some(end);
        }
        let video_due = video.as_ref().map(|f| origin + ticks(f.time - base));
        let audio_due = audio.as_ref().map(|c| {
            let at = origin + ticks(c.time - base);
            at.checked_sub(AUDIO_LEAD).unwrap_or(at)
        });
        let (due, is_video) = match (video_due, audio_due) {
            (None, None) => break,
            (Some(v), None) => (v, true),
            (None, Some(a)) => (a, false),
            (Some(v), Some(a)) => if v <= a { (v, true) } else { (a, false) },
        };
        let now = Instant::now();
        if due > now {
            std::thread::sleep((due - now).min(MAX_WAIT));
            continue;
        }
        if is_video {
            let Some(frame) = video.take() else { continue };
            let at = ticks(frame.time - base);
            if let Some(previous) = last_video
                && at > previous
            {
                frame_step = (at - previous).min(Duration::from_millis(250));
            }
            last_video = Some(at);
            end = end.max(at + frame_step);
            if now - due > MAX_LATE && skipped < MAX_SKIPPED {
                skipped += 1;
            } else {
                skipped = 0;
                let scaled = scale_bgra(&frame.pixels, frame.width, frame.height, frame.width as usize * 4, MAX_WIDTH);
                *slot.lock() = Some(scaled);
            }
            video = read_video(&mut reader);
        } else {
            let Some(chunk) = audio.take() else { continue };
            let start = ticks(chunk.time - base);
            let channels = usize::from(chunk.channels.max(1));
            let frames = chunk.samples.len() / channels;
            end = end.max(start + Duration::from_secs_f64(frames as f64 / f64::from(chunk.rate.max(1))));
            let at = origin.checked_add(start);
            if chunk.rate == SAMPLE_RATE {
                control.audio.push_interleaved(&chunk.samples, channels, at);
            } else {
                let samples = &chunk.samples;
                control.audio.push_resampled(frames, chunk.rate, at, |i| {
                    let left = samples[i * channels];
                    [left, if channels > 1 { samples[i * channels + 1] } else { left }]
                });
            }
            audio = read_audio(&mut reader);
        }
    }
    Some(end)
}
