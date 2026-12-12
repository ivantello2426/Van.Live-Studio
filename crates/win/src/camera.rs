// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Cámaras web con Media Foundation: enumera los dispositivos de captura y lee
//! su imagen ya convertida a BGRA (el Source Reader descomprime MJPEG y pasa
//! YUY2/NV12 a RGB32).

use crate::video::{partial_type, read_format, unpack_rgb32};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{PCWSTR, PWSTR, Result};

/// Una cámara conectada: `id` es el enlace simbólico del dispositivo, estable
/// entre sesiones y puertos; `name` es el nombre que ve la persona.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
}

/// Un fotograma BGRA de arriba abajo y sin relleno entre filas.
pub struct CameraFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Lee un atributo de texto de un dispositivo y libera la memoria de Media Foundation.
fn allocated_string(activate: &IMFActivate, key: &windows::core::GUID) -> Option<String> {
    let mut value = PWSTR::null();
    let mut length = 0u32;
    // SAFETY: los punteros son locales y válidos; la cadena devuelta la reserva
    // Media Foundation y se libera con `CoTaskMemFree` tras copiarla.
    unsafe {
        activate.GetAllocatedString(key, &mut value, &mut length).ok()?;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(value.0, length as usize));
        CoTaskMemFree(Some(value.0 as *const _));
        Some(text)
    }
}

/// Cámaras disponibles (vacío si no hay ninguna o el sistema no responde).
pub fn list() -> Vec<CameraInfo> {
    if crate::aac::startup().is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: se piden sólo dispositivos de captura de vídeo; la lista que
    // devuelve la API se recorre `count` veces y se libera entera al final.
    unsafe {
        let mut attributes = None;
        if MFCreateAttributes(&mut attributes, 1).is_err() {
            return out;
        }
        let Some(attributes) = attributes else { return out };
        if attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).is_err() {
            return out;
        }
        let mut devices: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFEnumDeviceSources(&attributes, &mut devices, &mut count).is_err() || devices.is_null() {
            return out;
        }
        for activate in std::slice::from_raw_parts(devices, count as usize).iter().flatten() {
            let id = allocated_string(activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK);
            let name = allocated_string(activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
            if let Some(id) = id.filter(|id| !id.is_empty()) {
                let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Cámara".to_string());
                out.push(CameraInfo { id, name });
            }
        }
        // Soltar cada `Option<IMFActivate>` antes de liberar el arreglo.
        for i in 0..count as usize {
            std::ptr::drop_in_place(devices.add(i));
        }
        CoTaskMemFree(Some(devices as *const _));
    }
    out
}

/// Un modo de captura que ofrece la cámara.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mode {
    index: u32,
    width: u32,
    height: u32,
    fps: f32,
}

/// Elige el mejor modo para `max_width` y `fps`: primero los que alcanzan la
/// fluidez pedida (una cámara en YUY2 a 1080p puede dar sólo 5 fps por USB 2),
/// y entre ellos el de más resolución que quepa. Si ninguno llega, el más fluido.
fn best_mode(modes: &[Mode], max_width: u32, fps: u32) -> Option<Mode> {
    let target = fps.max(1) as f32 - 0.5;
    let fits = |m: &&Mode| m.width <= max_width.max(160);
    let area = |m: &Mode| u64::from(m.width) * u64::from(m.height);
    let smooth = modes.iter().filter(fits).filter(|m| m.fps >= target);
    // Entre los fluidos, más píxeles; a igualdad, el fps más cercano al pedido.
    let pick = smooth.max_by(|a, b| {
        area(a)
            .cmp(&area(b))
            .then((b.fps - fps as f32).abs().total_cmp(&(a.fps - fps as f32).abs()))
    });
    pick.or_else(|| {
        modes
            .iter()
            .filter(fits)
            .max_by(|a, b| a.fps.total_cmp(&b.fps).then(area(a).cmp(&area(b))))
    })
    .or_else(|| modes.iter().min_by_key(|m| m.width))
    .copied()
}

pub struct CameraReader {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    width: u32,
    height: u32,
    stride: i32,
    fps: f32,
}

// SAFETY: el lector se mueve entero al hilo que lo usa y no se comparte;
// Media Foundation se inicializa en modo multihilo.
unsafe impl Send for CameraReader {}

impl CameraReader {
    /// Abre la cámara `id` (la primera si está vacío o ya no existe) al mayor
    /// tamaño de hasta `max_width` que mantenga `fps` fotogramas por segundo.
    pub fn open(id: &str, max_width: u32, fps: u32) -> Result<Self> {
        crate::aac::startup()?;
        let id = if id.is_empty() || !list().iter().any(|c| c.id == id) {
            list().into_iter().next().map(|c| c.id).ok_or_else(|| windows::core::Error::from(MF_E_NOT_FOUND))?
        } else {
            id.to_string()
        };
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` termina en cero y vive durante las llamadas; el resto
        // son objetos COM recién creados.
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or_else(|| windows::core::Error::from(MF_E_UNEXPECTED))?;
            attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
            attributes.SetString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, PCWSTR(wide.as_ptr()))?;
            let source = MFCreateDeviceSource(&attributes)?;
            match Self::configure(&source, max_width, fps) {
                Ok(this) => Ok(this),
                Err(e) => {
                    // Sin esto la cámara queda ocupada hasta que muera el proceso.
                    let _ = source.Shutdown();
                    Err(e)
                }
            }
        }
    }

    /// # Safety
    /// `source` debe ser una fuente de captura recién creada.
    unsafe fn configure(source: &IMFMediaSource, max_width: u32, fps: u32) -> Result<Self> {
        // SAFETY: el contrato de la función; los tipos que se piden son parciales
        // y los que se reciben son del propio lector.
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or_else(|| windows::core::Error::from(MF_E_UNEXPECTED))?;
            // Permite pasar YUY2/NV12/MJPEG a RGB32 y reintentar sin el procesado avanzado.
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(source, &attributes)?;
            let mut modes = Vec::new();
            let mut index = 0u32;
            while let Ok(native) = reader.GetNativeMediaType(VIDEO, index) {
                if let Ok(size) = native.GetUINT64(&MF_MT_FRAME_SIZE) {
                    let rate = native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                    let (num, den) = ((rate >> 32) as f32, (rate & 0xFFFF_FFFF) as f32);
                    modes.push(Mode {
                        index,
                        width: (size >> 32) as u32,
                        height: size as u32,
                        fps: if den > 0.0 { num / den } else { 0.0 },
                    });
                }
                index += 1;
            }
            let mode = best_mode(&modes, max_width, fps).ok_or_else(|| windows::core::Error::from(MF_E_INVALIDMEDIATYPE))?;
            let native = reader.GetNativeMediaType(VIDEO, mode.index)?;
            reader.SetCurrentMediaType(VIDEO, None, &native)?;
            let wanted = partial_type(&MFMediaType_Video, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(VIDEO, None, &wanted)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let (width, height, stride) = read_format(&reader.GetCurrentMediaType(VIDEO)?)?;
            Ok(Self { reader, source: source.clone(), width, height, stride, fps: mode.fps })
        }
    }

    /// Tamaño de la imagen.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Fotogramas por segundo del modo elegido.
    pub fn fps(&self) -> f32 {
        self.fps
    }

    /// El siguiente fotograma. Espera hasta que la cámara lo entregue; falla si
    /// se desconecta o deja de responder.
    pub fn next_frame(&mut self) -> Result<CameraFrame> {
        loop {
            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            // SAFETY: lectura síncrona con punteros a variables locales válidas.
            unsafe { self.reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))? };
            if flags & (MF_SOURCE_READERF_ERROR.0 as u32 | MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                return Err(MF_E_HW_MFT_FAILED_START_STREAMING.into());
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                // SAFETY: la pista está seleccionada y tiene tipo.
                let current = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
                (self.width, self.height, self.stride) = read_format(&current)?;
            }
            // Un hueco en la señal llega como muestra vacía: se sigue esperando.
            let Some(sample) = sample else { continue };
            // SAFETY: el búfer contiguo es válido para `length` bytes hasta `Unlock`.
            let pixels = unsafe {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut length = 0u32;
                buffer.Lock(&mut data, None, Some(&mut length))?;
                let source = std::slice::from_raw_parts(data, length as usize);
                let pixels = unpack_rgb32(source, self.width, self.height, self.stride);
                buffer.Unlock()?;
                pixels
            };
            return Ok(CameraFrame { width: self.width, height: self.height, pixels });
        }
    }
}

impl Drop for CameraReader {
    fn drop(&mut self) {
        // SAFETY: detener la fuente libera la cámara para otras aplicaciones.
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(index: u32, width: u32, height: u32, fps: f32) -> Mode {
        Mode { index, width, height, fps }
    }

    #[test]
    fn prefers_smooth_modes_over_resolution() {
        // YUY2 4K a 5 fps no sirve para emitir: gana el 1080p30 en MJPEG.
        let modes = [mode(0, 3840, 2160, 5.0), mode(1, 1920, 1080, 30.0), mode(2, 1280, 720, 30.0)];
        assert_eq!(best_mode(&modes, 1920, 30).map(|m| m.index), Some(1));
    }

    #[test]
    fn respects_the_width_cap() {
        let modes = [mode(0, 3840, 2160, 30.0), mode(1, 1280, 720, 30.0)];
        assert_eq!(best_mode(&modes, 1920, 30).map(|m| m.index), Some(1));
    }

    #[test]
    fn falls_back_to_the_smoothest_mode() {
        let modes = [mode(0, 1920, 1080, 15.0), mode(1, 1280, 720, 24.0), mode(2, 640, 480, 15.0)];
        assert_eq!(best_mode(&modes, 1920, 30).map(|m| m.index), Some(1));
    }

    #[test]
    fn takes_the_closest_rate_at_equal_size() {
        let modes = [mode(0, 1920, 1080, 60.0), mode(1, 1920, 1080, 30.0)];
        assert_eq!(best_mode(&modes, 1920, 30).map(|m| m.index), Some(1));
    }

    #[test]
    fn uses_the_smallest_when_nothing_fits() {
        let modes = [mode(0, 3840, 2160, 30.0), mode(1, 2560, 1440, 30.0)];
        assert_eq!(best_mode(&modes, 1280, 30).map(|m| m.index), Some(1));
    }

    #[test]
    fn empty_list_has_no_mode() {
        assert_eq!(best_mode(&[], 1920, 30), None);
    }
}
