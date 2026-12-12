// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Codificador AAC-LC de Media Foundation: 48 kHz estéreo a 160 kbps.

use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{Error, Result};

const CHANNELS: u32 = 2;
/// Muestras por canal de un cuadro AAC.
pub const FRAME_SAMPLES: usize = 1024;

pub struct AacEncoder {
    transform: IMFTransform,
    rate: u32,
    output_size: u32,
    samples_in: u64,
}

// SAFETY: `AacEncoder` inicializa COM con `COINIT_MULTITHREADED` y se accede
// exclusivamente tras un `Mutex` desde un único hilo cada vez.
unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new() -> Result<Self> {
        Self::with_params(48_000, 160_000)
    }

    /// Crea un codificador AAC-LC a `rate` Hz (44 100 o 48 000) y `bitrate_bps`.
    pub fn with_params(rate: u32, bitrate_bps: u32) -> Result<Self> {
        startup()?;
        // SAFETY: COM está inicializado y el CLSID es el del codificador de Windows.
        let transform: IMFTransform = unsafe { CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER) }?;
        let rate = if rate == 44_100 { 44_100 } else { 48_000 };
        // Media Foundation AAC MFT acepta 96, 128, 160 o 192 kbps.
        let bytes_per_second = match bitrate_bps {
            ..=112_000 => 12_000,
            112_001..=144_000 => 16_000,
            144_001..=176_000 => 20_000,
            _ => 24_000,
        };
        let output = media_type(&MFAudioFormat_AAC, rate, bytes_per_second)?;
        let input = media_type(&MFAudioFormat_PCM, rate, rate * CHANNELS * 2)?;
        // SAFETY: tipos completos; el codificador exige fijar antes la salida.
        let output_size = unsafe {
            transform.SetOutputType(0, &output, 0)?;
            transform.SetInputType(0, &input, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.GetOutputStreamInfo(0)?.cbSize
        };
        Ok(Self { transform, rate, output_size: output_size.max(8192), samples_in: 0 })
    }

    pub fn reset(&mut self) {
        self.samples_in = 0;
        // SAFETY: mensaje estándar de vaciado del MFT.
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
    }

    /// Codifica PCM estéreo intercalado y devuelve los cuadros AAC (sin ADTS)
    /// que estén listos; los primeros pueden tardar una llamada.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<Vec<u8>>> {
        let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let sample = sample_with_capacity(bytes.len() as u32)?;
        let frames = (pcm.len() / CHANNELS as usize) as u64;
        let rate = self.rate;
        let ticks = |samples: u64| (samples * 10_000_000 / u64::from(rate)) as i64;
        // SAFETY: el búfer se creó con `bytes.len()` de capacidad y sólo se
        // escribe esa cantidad mientras está bloqueado.
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            sample.SetSampleTime(ticks(self.samples_in))?;
            sample.SetSampleDuration(ticks(frames))?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.samples_in += frames;
        let mut packets = Vec::new();
        while let Some(packet) = self.output()? {
            packets.push(packet);
        }
        Ok(packets)
    }

    fn output(&mut self) -> Result<Option<Vec<u8>>> {
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(Some(sample_with_capacity(self.output_size)?)),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        // SAFETY: un único flujo de salida con una muestra del tamaño que pide.
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [buffer] = buffers;
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        match result {
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            other => other?,
        }
        let Some(sample) = sample else { return Err(Error::from(MF_E_UNEXPECTED)) };
        // SAFETY: `data` es válido para `length` bytes hasta `Unlock`.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let packet = std::slice::from_raw_parts(data, length as usize).to_vec();
            buffer.Unlock()?;
            Ok(Some(packet))
        }
    }
}

fn media_type(subtype: &windows::core::GUID, rate: u32, bytes_per_second: u32) -> Result<IMFMediaType> {
    // SAFETY: sólo se asignan atributos a un tipo recién creado.
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        kind.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
        Ok(kind)
    }
}

fn sample_with_capacity(bytes: u32) -> Result<IMFSample> {
    // SAFETY: crear una muestra y un búfer propios no tiene requisitos.
    unsafe {
        let sample = MFCreateSample()?;
        sample.AddBuffer(&MFCreateMemoryBuffer(bytes)?)?;
        Ok(sample)
    }
}

/// Inicializa COM (multihilo) en el hilo actual y Media Foundation una vez por proceso.
pub(crate) fn startup() -> Result<()> {
    static STARTUP: OnceLock<Result<()>> = OnceLock::new();
    // SAFETY: inicializar COM en este hilo no tiene requisitos previos; si el
    // hilo ya inicializó COM en otro apartamento (p. ej. STA en la UI),
    // `RPC_E_CHANGED_MODE` indica que COM ya está listo y podemos continuar.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        hr.ok()?;
    }
    // SAFETY: se llama una vez, con la versión de las cabeceras.
    STARTUP.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }).clone()
}
