// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Lector de archivos de vídeo con el Source Reader de Media Foundation: da la
//! imagen ya convertida a BGRA y el audio en `f32` intercalado.

use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, PCWSTR, Result};

/// Un fotograma BGRA (el cuarto byte no es alfa fiable), de arriba abajo y sin
/// relleno entre filas.
pub struct VideoFrame {
    /// Hora de presentación, en unidades de 100 ns.
    pub time: i64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Un tramo de audio `f32` intercalado.
pub struct AudioChunk {
    /// Hora de presentación, en unidades de 100 ns.
    pub time: i64,
    pub channels: u16,
    pub rate: u32,
    pub samples: Vec<f32>,
}

pub struct VideoReader {
    reader: IMFSourceReader,
    has_video: bool,
    has_audio: bool,
    width: u32,
    height: u32,
    stride: i32,
    channels: u16,
    rate: u32,
}

// SAFETY: el lector sólo se usa desde el hilo que lo posee (se mueve entero a
// él); Media Foundation se inicializa en modo multihilo.
unsafe impl Send for VideoReader {}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

impl VideoReader {
    /// Abre `path`. Falla si no tiene ni imagen ni audio que se puedan decodificar.
    pub fn open(path: &str) -> Result<Self> {
        crate::aac::startup()?;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let reader = create_reader(&wide, &MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING)
            .or_else(|_| create_reader(&wide, &MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING))?;
        let mut this = Self { reader, has_video: false, has_audio: false, width: 0, height: 0, stride: 0, channels: 2, rate: 48_000 };
        // SAFETY: el lector es válido; los tipos parciales sólo fijan el formato.
        unsafe {
            let _ = this.reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            if this.reader.SetStreamSelection(VIDEO, true).is_ok() {
                let wanted = partial_type(&MFMediaType_Video, &MFVideoFormat_RGB32)?;
                this.has_video = this.reader.SetCurrentMediaType(VIDEO, None, &wanted).is_ok();
                if !this.has_video {
                    let _ = this.reader.SetStreamSelection(VIDEO, false);
                }
            }
            if this.reader.SetStreamSelection(AUDIO, true).is_ok() {
                let wanted = partial_type(&MFMediaType_Audio, &MFAudioFormat_Float)?;
                this.has_audio = this.reader.SetCurrentMediaType(AUDIO, None, &wanted).is_ok();
                if !this.has_audio {
                    let _ = this.reader.SetStreamSelection(AUDIO, false);
                }
            }
        }
        if !this.has_video && !this.has_audio {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        if this.has_video {
            this.refresh_video_format()?;
        }
        if this.has_audio {
            this.refresh_audio_format()?;
        }
        Ok(this)
    }

    pub fn has_video(&self) -> bool {
        self.has_video
    }

    pub fn has_audio(&self) -> bool {
        self.has_audio
    }

    /// Tamaño de la imagen (0 × 0 sin pista de vídeo).
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn refresh_video_format(&mut self) -> Result<()> {
        // SAFETY: la pista de vídeo está seleccionada y tiene tipo.
        let current = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
        (self.width, self.height, self.stride) = read_format(&current)?;
        Ok(())
    }

    fn refresh_audio_format(&mut self) -> Result<()> {
        // SAFETY: la pista de audio está seleccionada y tiene tipo.
        unsafe {
            let current = self.reader.GetCurrentMediaType(AUDIO)?;
            self.channels = current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2).clamp(1, 32) as u16;
            self.rate = current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(48_000);
        }
        Ok(())
    }

    /// El siguiente fotograma, o `None` al final de la pista.
    pub fn next_video(&mut self) -> Result<Option<VideoFrame>> {
        if !self.has_video {
            return Ok(None);
        }
        loop {
            let Some((time, sample, changed)) = self.read(VIDEO)? else { return Ok(None) };
            if changed {
                self.refresh_video_format()?;
            }
            let Some(sample) = sample else { continue };
            let (width, height, stride) = (self.width, self.height, self.stride);
            // SAFETY: el búfer contiguo es válido para `length` bytes hasta `Unlock`.
            let pixels = unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut length = 0u32;
                buffer.Lock(&mut data, None, Some(&mut length))?;
                let source = std::slice::from_raw_parts(data, length as usize);
                let pixels = unpack_rgb32(source, width, height, stride);
                buffer.Unlock()?;
                pixels
            };
            return Ok(Some(VideoFrame { time, width, height, pixels }));
        }
    }

    /// El siguiente tramo de audio, o `None` al final de la pista.
    pub fn next_audio(&mut self) -> Result<Option<AudioChunk>> {
        if !self.has_audio {
            return Ok(None);
        }
        loop {
            let Some((time, sample, changed)) = self.read(AUDIO)? else { return Ok(None) };
            if changed {
                self.refresh_audio_format()?;
            }
            let Some(sample) = sample else { continue };
            // SAFETY: igual que en `next_video`; el contenido son `f32` alineados.
            let samples = unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut length = 0u32;
                buffer.Lock(&mut data, None, Some(&mut length))?;
                let bytes = std::slice::from_raw_parts(data, length as usize);
                let samples: Vec<f32> = bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect();
                buffer.Unlock()?;
                samples
            };
            return Ok(Some(AudioChunk { time, channels: self.channels, rate: self.rate, samples }));
        }
    }

    /// Lee una muestra de `stream`: `None` al final; si no, su hora, la muestra
    /// (puede faltar en un hueco) y si cambió el formato.
    fn read(&self, stream: u32) -> Result<Option<(i64, Option<IMFSample>, bool)>> {
        let mut flags = 0u32;
        let mut time = 0i64;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: lectura síncrona con punteros a variables locales válidas.
        unsafe { self.reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))? };
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(MF_E_UNEXPECTED.into());
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 && sample.is_none() {
            return Ok(None);
        }
        let changed = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
        Ok(Some((time, sample, changed)))
    }
}

fn create_reader(wide: &[u16], processing: &GUID) -> Result<IMFSourceReader> {
    // SAFETY: `wide` termina en cero y vive durante la llamada.
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.ok_or_else(|| windows::core::Error::from(MF_E_UNEXPECTED))?;
        attributes.SetUINT32(processing, 1)?;
        MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes)
    }
}

/// Tamaño visible y paso de fila (negativo: de abajo arriba) de un tipo RGB32.
pub(crate) fn read_format(current: &IMFMediaType) -> Result<(u32, u32, i32)> {
    // SAFETY: lecturas de atributos sobre un tipo de medio válido.
    unsafe {
        let packed = current.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (mut width, mut height) = ((packed >> 32) as u32, packed as u32);
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(width as i32 * 4);
        // La apertura visible descuenta el relleno del códec (1088 → 1080).
        let mut aperture = MFVideoArea::default();
        let blob = std::slice::from_raw_parts_mut((&raw mut aperture).cast::<u8>(), size_of::<MFVideoArea>());
        if current.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None).is_ok()
            && aperture.OffsetX.value == 0
            && aperture.OffsetY.value == 0
            && aperture.Area.cx > 0
            && aperture.Area.cy > 0
            && aperture.Area.cx as u32 <= width
            && aperture.Area.cy as u32 <= height
        {
            width = aperture.Area.cx as u32;
            height = aperture.Area.cy as u32;
        }
        Ok((width, height, stride))
    }
}

/// Copia un búfer RGB32 de `stride` bytes por fila (negativo: de abajo arriba)
/// a una imagen BGRA de arriba abajo y sin relleno. Cada fila se lee sólo si cabe entera.
pub(crate) fn unpack_rgb32(source: &[u8], width: u32, height: u32, stride: i32) -> Vec<u8> {
    let row = width as usize * 4;
    let mut pixels = vec![0u8; row * height as usize];
    let pitch = stride.unsigned_abs() as usize;
    for y in 0..height as usize {
        let src_y = if stride < 0 { height as usize - 1 - y } else { y };
        let at = src_y * pitch;
        if at + row <= source.len() {
            pixels[y * row..(y + 1) * row].copy_from_slice(&source[at..at + row]);
        }
    }
    pixels
}

pub(crate) fn partial_type(major: &GUID, subtype: &GUID) -> Result<IMFMediaType> {
    // SAFETY: crear y rellenar un tipo de medio nuevo no tiene requisitos.
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        Ok(media)
    }
}
