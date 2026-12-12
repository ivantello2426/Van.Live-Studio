// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Micrófono y sonido del sistema (WASAPI, en bucle) mezclados a 48 kHz estéreo.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const RATE: u32 = 48_000;
/// Máximo acumulado por fuente (250 ms estéreo): si el reloj del dispositivo
/// adelanta al nuestro, se descarta lo más antiguo en vez de retrasar el audio.
const MAX_QUEUED: usize = RATE as usize / 4 * 2;

/// Un valor `f32` compartido entre la interfaz y el hilo de emisión.
#[derive(Default)]
pub struct Level(AtomicU32);

impl Level {
    pub fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// Control de una fuente: lo cambia la interfaz en plena emisión.
pub struct Channel {
    pub enabled: AtomicBool,
    /// Ganancia lineal: 1 es 0 dB.
    pub volume: Level,
    /// Pico (izquierdo, derecho) del último bloque mezclado.
    pub peak: [Level; 2],
}

impl Default for Channel {
    fn default() -> Self {
        Self { enabled: AtomicBool::new(true), volume: Level::new(1.0), peak: Default::default() }
    }
}

#[derive(Default)]
pub struct Mix {
    pub microphone: Channel,
    pub system: Channel,
    /// Pico de la salida.
    pub master: [Level; 2],
}

impl Mix {
    /// Deja los vúmetros a cero cuando no hay ninguna sesión.
    pub fn silence(&self) {
        for level in self.microphone.peak.iter().chain(&self.system.peak).chain(&self.master) {
            level.set(0.0);
        }
    }
}

fn peaks(samples: &[f32]) -> [f32; 2] {
    samples.chunks_exact(2).fold([0.0, 0.0], |peak, frame| [peak[0].max(frame[0].abs()), peak[1].max(frame[1].abs())])
}

type Queue = Arc<Mutex<VecDeque<f32>>>;

struct Source {
    queue: Queue,
    microphone: bool,
    _stream: cpal::Stream,
}

#[derive(Default)]
pub struct Mixer(Vec<Source>);

impl Mixer {
    /// Abre los dispositivos predeterminados. Uno que falle no impide emitir:
    /// se devuelve el aviso.
    pub fn open() -> (Self, Vec<String>) {
        let (mut mixer, mut warnings) = (Self::default(), Vec::new());
        for microphone in [true, false] {
            match open_source(microphone) {
                Ok(source) => mixer.0.push(source),
                Err(error) => {
                    let name = if microphone { "micrófono" } else { "sonido del sistema" };
                    warnings.push(format!("sin {name}: {error}"));
                }
            }
        }
        (mixer, warnings)
    }

    /// Descarta lo acumulado, para que el audio empiece a la vez que el vídeo.
    pub fn clear(&self) {
        self.0.iter().for_each(|source| source.queue.lock().clear());
    }

    /// Rellena `out` (estéreo intercalado); lo que falte queda en silencio.
    pub fn mix(&self, mix: &Mix, out: &mut [i16]) {
        let mut sum = vec![0f32; out.len()];
        for source in &self.0 {
            let channel = if source.microphone { &mix.microphone } else { &mix.system };
            let gain = if channel.enabled.load(Ordering::Relaxed) { channel.volume.get() } else { 0.0 };
            let mut queue = source.queue.lock();
            let take = queue.len().min(sum.len());
            // Una fuente silenciada también se consume, para no quedar atrasada.
            let samples: Vec<f32> = queue.drain(..take).map(|sample| sample * gain).collect();
            for (total, sample) in sum.iter_mut().zip(&samples) {
                *total += sample;
            }
            for (level, peak) in channel.peak.iter().zip(peaks(&samples)) {
                level.set(peak.min(1.0));
            }
        }
        for (level, peak) in mix.master.iter().zip(peaks(&sum)) {
            level.set(peak.min(1.0));
        }
        for (out, sample) in out.iter_mut().zip(sum) {
            *out = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
        }
    }
}

fn open_source(microphone: bool) -> Result<Source, String> {
    let host = cpal::default_host();
    // Abrir como entrada un dispositivo de salida captura lo que suena (loopback).
    let (device, config) = if microphone {
        let device = host.default_input_device().ok_or("no hay dispositivo")?;
        let config = device.default_input_config();
        (device, config)
    } else {
        let device = host.default_output_device().ok_or("no hay dispositivo")?;
        let config = device.default_output_config();
        (device, config)
    };
    let config = config.map_err(|error| error.to_string())?;
    let queue = Queue::default();
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, config.config(), queue.clone(), |s| s),
        cpal::SampleFormat::I16 => build::<i16>(&device, config.config(), queue.clone(), |s| f32::from(s) / 32768.0),
        other => return Err(format!("formato no admitido: {other}")),
    }?;
    stream.play().map_err(|error| error.to_string())?;
    Ok(Source { queue, microphone, _stream: stream })
}

fn build<T: cpal::SizedSample + 'static>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    queue: Queue,
    to_f32: fn(T) -> f32,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels.max(1));
    let mut resampler = Resampler::new(config.sample_rate);
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut queue = queue.lock();
                for frame in data.chunks_exact(channels) {
                    let left = to_f32(frame[0]);
                    let right = frame.get(1).map_or(left, |&sample| to_f32(sample));
                    resampler.push([left, right], &mut queue);
                }
                let excess = queue.len().saturating_sub(MAX_QUEUED);
                queue.drain(..excess);
            },
            |error| eprintln!("Audio: {error}"),
            None,
        )
        .map_err(|error| error.to_string())
}

/// Remuestreo lineal a 48 kHz.
struct Resampler {
    /// Muestras de entrada por cada muestra de salida.
    step: f64,
    /// Posición de la siguiente salida, entre `previous` (0) y la actual (1).
    position: f64,
    previous: [f32; 2],
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Self { step: f64::from(rate) / f64::from(RATE), position: 0.0, previous: [0.0; 2] }
    }

    fn push(&mut self, frame: [f32; 2], out: &mut VecDeque<f32>) {
        while self.position < 1.0 {
            let t = self.position as f32;
            out.extend((0..2).map(|c| self.previous[c] + (frame[c] - self.previous[c]) * t));
            self.position += self.step;
        }
        self.position -= 1.0;
        self.previous = frame;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_to_48_khz() {
        for rate in [44_100, 48_000, 96_000] {
            let (mut resampler, mut out) = (Resampler::new(rate), VecDeque::new());
            (0..rate).for_each(|_| resampler.push([0.5, -0.5], &mut out));
            assert!((out.len() as i64 / 2 - i64::from(RATE)).abs() <= 2, "{rate}: {}", out.len() / 2);
        }
    }

    /// Necesita dispositivos reales: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn opens_default_devices() {
        let (mixer, warnings) = Mixer::open();
        std::thread::sleep(std::time::Duration::from_millis(500));
        for source in &mixer.0 {
            println!("micrófono={} muestras={}", source.microphone, source.queue.lock().len() / 2);
        }
        println!("avisos: {warnings:?}");
        // Puede no haber micrófono; la salida de audio sí se espera.
        assert!(mixer.0.iter().any(|source| !source.microphone), "{warnings:?}");
    }
}
