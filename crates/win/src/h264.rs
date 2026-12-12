// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Codificador H.264 nativo de Windows vía Media Foundation:
//! intenta primero codificadores por hardware (NVENC, Intel QuickSync, AMD AMF)
//! y, si no están disponibles, el MFT H.264 de Microsoft (High Profile + BT.709).

use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{Error, Interface, Result};

/// Perfil H.264 para Media Foundation (`eAVEncH264VProfile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum H264Profile {
    Baseline = 66,
    Main = 77,
    High = 100,
}

#[derive(Clone, Debug)]
pub struct H264Config {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub keyframe_sec: u32,
    pub profile: H264Profile,
    pub cbr: bool,
    pub prefer_hardware: bool,
}

/// Un paquete H.264 en Annex B devuelto por Media Foundation.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

pub struct MfH264Encoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    event_gen: Option<IMFMediaEventGenerator>,
    /// Tokens `METransformNeedInput` ya recibidos del MFT asíncrono y aún no consumidos.
    pending_inputs: usize,
    provides_samples: bool,
    output_size: u32,
    width: u32,
    height: u32,
    fps: u32,
    frame_index: u64,
    nv12: Vec<u8>,
    pub hardware: bool,
    pub name: String,
}

// SAFETY: `MfH264Encoder` inicializa COM con `COINIT_MULTITHREADED` (o acepta
// el apartamento ya inicializado) y se accede exclusivamente tras un `Mutex`.
unsafe impl Send for MfH264Encoder {}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

impl MfH264Encoder {
    pub fn new(cfg: &H264Config) -> Result<Self> {
        static STARTUP: OnceLock<Result<()>> = OnceLock::new();
        // SAFETY: inicializar COM en este hilo; `RPC_E_CHANGED_MODE` indica que ya estaba listo.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            hr.ok()?;
        }
        // SAFETY: se llama una vez por proceso con `MF_VERSION`.
        STARTUP.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }).clone()?;

        let mut last_err = Error::from(MF_E_TOPO_CODEC_NOT_FOUND);
        let passes: &[bool] = if cfg.prefer_hardware { &[true, false] } else { &[false] };
        for &want_hw in passes {
            match Self::try_open(cfg, want_hw) {
                Ok(enc) => return Ok(enc),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn try_open(cfg: &H264Config, hardware: bool) -> Result<Self> {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let flags = if hardware {
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
        } else {
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
        };
        let mut raw_activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: punteros de salida válidos; liberamos el arreglo con `CoTaskMemFree`.
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut raw_activates,
                &mut count,
            )?;
        }
        if count == 0 || raw_activates.is_null() {
            return Err(Error::from(MF_E_TOPO_CODEC_NOT_FOUND));
        }

        // Recoge los `IMFActivate` en un Vec de Rust y libera la memoria COM del arreglo.
        let activates: Vec<IMFActivate> = unsafe {
            let slice = std::slice::from_raw_parts_mut(raw_activates, count as usize);
            let mut list = Vec::with_capacity(count as usize);
            for slot in slice.iter_mut() {
                if let Some(act) = slot.take() {
                    list.push(act);
                }
            }
            CoTaskMemFree(Some(raw_activates.cast()));
            list
        };

        let mut last_err = Error::from(MF_E_TOPO_CODEC_NOT_FOUND);
        for activate in activates {
            let name = friendly_name(&activate).unwrap_or_else(|| {
                if hardware { "Media Foundation H.264 (HW)".into() } else { "Media Foundation H.264".into() }
            });
            match Self::configure_activate(&activate, cfg, hardware, name) {
                Ok(enc) => return Ok(enc),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn configure_activate(activate: &IMFActivate, cfg: &H264Config, hardware: bool, name: String) -> Result<Self> {
        // SAFETY: `activate` proviene de `MFTEnumEx`.
        let transform: IMFTransform = unsafe { activate.ActivateObject()? };

        // Si el MFT es asíncrono (típico en hardware NVENC/QSV/AMF), hay que desbloquearlo antes.
        let mut event_gen = None;
        // SAFETY: consulta de atributos estándar del MFT.
        if let Ok(attrs) = unsafe { transform.GetAttributes() } {
            let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
            if is_async {
                // SAFETY: desbloqueo documentado por Microsoft para usar MFT asíncronos directamente.
                let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
                event_gen = transform.cast::<IMFMediaEventGenerator>().ok();
            }
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }

        let codec_api = transform.cast::<ICodecAPI>().ok();
        if let Some(api) = &codec_api {
            apply_codec_api(api, cfg);
        }

        let out_type = video_output_type(cfg)?;
        let in_type = video_input_type(cfg)?;

        // SAFETY: el codificador H.264 de Media Foundation exige fijar salida antes que entrada.
        let (provides_samples, output_size) = unsafe {
            transform.SetOutputType(0, &out_type, 0)?;
            transform.SetInputType(0, &in_type, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
            (provides, info.cbSize.max(512 * 1024))
        };

        let nv12_len = (cfg.width as usize * cfg.height as usize * 3) / 2;
        Ok(Self {
            transform,
            codec_api,
            event_gen,
            pending_inputs: 0,
            provides_samples,
            output_size,
            width: cfg.width,
            height: cfg.height,
            fps: cfg.fps.max(1),
            frame_index: 0,
            nv12: vec![0u8; nv12_len],
            hardware,
            name,
        })
    }

    pub fn force_keyframe(&mut self) {
        if let Some(api) = &self.codec_api {
            let val = VARIANT::from(1u32);
            // SAFETY: propiedad estándar `CODECAPI_AVEncVideoForceKeyFrame`.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &val) };
        }
    }

    /// Convierte BGRA a NV12 (BT.709) y codifica un fotograma H.264.
    pub fn encode_bgra(&mut self, bgra: &[u8], force_idr: bool) -> Result<Vec<EncodedFrame>> {
        if force_idr {
            self.force_keyframe();
        }
        bgra_to_nv12_bt709(bgra, self.width as usize, self.height as usize, &mut self.nv12);
        let sample = self.create_input_sample()?;

        if self.event_gen.is_some() {
            self.encode_async(&sample)
        } else {
            self.encode_sync(&sample)
        }
    }

    fn create_input_sample(&mut self) -> Result<IMFSample> {
        let len = self.nv12.len() as u32;
        let duration = 10_000_000i64 / i64::from(self.fps);
        let pts = self.frame_index as i64 * duration;
        self.frame_index += 1;
        // SAFETY: creamos una muestra y copiamos `self.nv12` completo dentro del rango bloqueado.
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(len)?;
            let mut dst = std::ptr::null_mut();
            buffer.Lock(&mut dst, None, None)?;
            std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), dst, self.nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            Ok(sample)
        }
    }

    fn encode_sync(&mut self, sample: &IMFSample) -> Result<Vec<EncodedFrame>> {
        // SAFETY: `sample` es un cuadro NV12 válido del tamaño configurado.
        unsafe { self.transform.ProcessInput(0, sample, 0)? };
        let mut out = Vec::new();
        while let Some(frame) = self.pull_output()? {
            out.push(frame);
        }
        Ok(out)
    }

    fn encode_async(&mut self, sample: &IMFSample) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        let events = self.event_gen.as_ref().cloned().ok_or_else(|| Error::from(MF_E_UNEXPECTED))?;

        // 1. Si ya teníamos un token `METransformNeedInput` guardado, alimentamos el cuadro al instante.
        let mut fed = if self.pending_inputs > 0 {
            self.pending_inputs -= 1;
            // SAFETY: el MFT asíncrono ya solicitó esta entrada con `METransformNeedInput`.
            unsafe { self.transform.ProcessInput(0, sample, 0)? };
            true
        } else {
            false
        };

        // 2. Si aún no pudimos alimentar, esperamos a `METransformNeedInput` recogiendo cualquier salida previa.
        while !fed {
            // SAFETY: espera síncrona de evento estándar del MFT asíncrono.
            let event = unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))? };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                unsafe { self.transform.ProcessInput(0, sample, 0)? };
                fed = true;
            } else if kind == METransformHaveOutput.0 as u32 {
                if let Some(frame) = self.pull_output()? {
                    out.push(frame);
                }
            }
        }

        // 3. Drenamos sin bloquear todos los eventos ya listos (salidas y nuevos `NeedInput` sin perder ni uno).
        loop {
            // SAFETY: `MF_EVENT_FLAG_NO_WAIT` devuelve `MF_E_NO_EVENTS_AVAILABLE` si no hay más eventos.
            let res = unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) };
            let event = match res {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(e),
            };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.pending_inputs += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                if let Some(frame) = self.pull_output()? {
                    out.push(frame);
                }
            }
        }

        // 4. Si aún no salió ningún paquete en esta llamada y el MFT tampoco pidió otra entrada,
        // esperamos un evento para recibir la salida de este frame con mínima latencia.
        if out.is_empty() && self.pending_inputs == 0 {
            let event = unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))? };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.pending_inputs += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                if let Some(frame) = self.pull_output()? {
                    out.push(frame);
                }
            }
        }
        Ok(out)
    }

    fn pull_output(&mut self) -> Result<Option<EncodedFrame>> {
        let prealloc = if self.provides_samples {
            None
        } else {
            // SAFETY: reserva búfer de salida del tamaño solicitado por el MFT.
            unsafe {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(s)
            }
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(prealloc),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: flujo de salida 0 único.
        let res = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [buf] = buffers;
        let sample = ManuallyDrop::into_inner(buf.pSample);
        drop(ManuallyDrop::into_inner(buf.pEvents));

        match res {
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // Relee el tipo de salida actualizado por el MFT y reintenta una vez.
                if let Ok(updated) = unsafe { self.transform.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { self.transform.SetOutputType(0, &updated, 0) };
                }
                return Ok(None);
            }
            other => other?,
        }

        let Some(sample) = sample else { return Ok(None) };
        // SAFETY: lee los bytes contiguos y el atributo `CleanPoint` de la muestra entregada.
        unsafe {
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            Ok(Some(EncodedFrame { data, keyframe }))
        }
    }
}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        // SAFETY: aviso de fin de flujo antes de soltar el MFT.
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) };
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) };
    }
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    // SAFETY: consulta de cadena UTF-16 estándar en `IMFAttributes`.
    unsafe {
        let len = activate.GetStringLength(&MFT_FRIENDLY_NAME_Attribute).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

fn apply_codec_api(api: &ICodecAPI, cfg: &H264Config) {
    // 0 = CBR (`eAVEncCommonRateControlMode_CBR`), 3 = Quality/Unconstrained VBR
    let rc_mode: u32 = if cfg.cbr { 0 } else { 2 };
    let gop: u32 = (cfg.fps.max(1) * cfg.keyframe_sec.max(1)).max(cfg.fps.max(1));
    let props: [(&windows::core::GUID, VARIANT); 4] = [
        (&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(rc_mode)),
        (&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(cfg.bitrate_bps)),
        (&CODECAPI_AVEncMPVGOPSize, VARIANT::from(gop)),
        (&CODECAPI_AVLowLatencyMode, VARIANT::from(true)),
    ];
    for (guid, val) in props {
        // SAFETY: propiedades documentadas de `ICodecAPI`; ignoramos si un MFT concreto no admite alguna.
        let _ = unsafe { api.SetValue(guid, &val) };
    }
}

fn video_output_type(cfg: &H264Config) -> Result<IMFMediaType> {
    // SAFETY: configura atributos de un `IMFMediaType` recién creado.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        ty.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.width, cfg.height))?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps.max(1), 1))?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
        ty.SetUINT32(&MF_MT_MPEG2_PROFILE, cfg.profile as u32)?;
        ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(ty)
    }
}

fn video_input_type(cfg: &H264Config) -> Result<IMFMediaType> {
    // SAFETY: configura atributos de entrada NV12 BT.709 en un `IMFMediaType` nuevo.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(cfg.width, cfg.height))?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps.max(1), 1))?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
        ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(ty)
    }
}

/// Convierte BGRA8 a NV12 (rango vídeo limitado, matriz BT.709 HD) con aritmética entera.
///
/// Coeficientes BT.709 limitados (Y ∈ [16, 235], U/V ∈ [16, 240]):
///   Y = (( 47*R + 157*G +  16*B + 128) >> 8) + 16
///   U = ((-26*R -  87*G + 112*B + 128) >> 8) + 128
///   V = ((112*R - 102*G -  10*B + 128) >> 8) + 128
pub fn bgra_to_nv12_bt709(bgra: &[u8], width: usize, height: usize, nv12: &mut [u8]) {
    let y_size = width * height;
    let (y_plane, uv_plane) = nv12.split_at_mut(y_size);
    let stride = width * 4;

    for y in (0..height).step_by(2) {
        let r0 = y * stride;
        let r1 = (y + 1).min(height - 1) * stride;
        let y0_off = y * width;
        let y1_off = (y + 1).min(height - 1) * width;
        let uv_off = (y / 2) * width;

        for x in (0..width).step_by(2) {
            let p00 = r0 + x * 4;
            let p01 = p00 + 4;
            let p10 = r1 + x * 4;
            let p11 = p10 + 4;

            let (b00, g00, rr00) = (i32::from(bgra[p00]), i32::from(bgra[p00 + 1]), i32::from(bgra[p00 + 2]));
            let (b01, g01, rr01) = (i32::from(bgra[p01]), i32::from(bgra[p01 + 1]), i32::from(bgra[p01 + 2]));
            let (b10, g10, rr10) = (i32::from(bgra[p10]), i32::from(bgra[p10 + 1]), i32::from(bgra[p10 + 2]));
            let (b11, g11, rr11) = (i32::from(bgra[p11]), i32::from(bgra[p11 + 1]), i32::from(bgra[p11 + 2]));

            y_plane[y0_off + x] = (((47 * rr00 + 157 * g00 + 16 * b00 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_plane[y0_off + x + 1] = (((47 * rr01 + 157 * g01 + 16 * b01 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_plane[y1_off + x] = (((47 * rr10 + 157 * g10 + 16 * b10 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_plane[y1_off + x + 1] = (((47 * rr11 + 157 * g11 + 16 * b11 + 128) >> 8) + 16).clamp(16, 235) as u8;

            let r = (rr00 + rr01 + rr10 + rr11 + 2) >> 2;
            let g = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b = (b00 + b01 + b10 + b11 + 2) >> 2;

            uv_plane[uv_off + x] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_plane[uv_off + x + 1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_1080p60_high_profile_bt709() {
        let cfg = H264Config {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 6_000_000,
            keyframe_sec: 2,
            profile: H264Profile::High,
            cbr: true,
            prefer_hardware: true,
        };
        let mut enc = MfH264Encoder::new(&cfg).expect("Media Foundation H.264 debe abrir en Windows");
        println!("Encoder activo: {} (hardware={})", enc.name, enc.hardware);
        let mut bgra = vec![0u8; 1920 * 1080 * 4];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 256) as u8;
            px[1] = ((i / 1920) % 256) as u8;
            px[2] = 180;
            px[3] = 255;
        }
        let mut total_packets = 0usize;
        let mut saw_keyframe = false;
        let start = std::time::Instant::now();
        for i in 0..60 {
            let frames = enc.encode_bgra(&bgra, i == 0).expect("codificación H.264");
            for f in frames {
                assert!(!f.data.is_empty());
                saw_keyframe |= f.keyframe;
                total_packets += 1;
            }
        }
        let elapsed = start.elapsed();
        let fps = 60.0 / elapsed.as_secs_f64();
        println!("60 cuadros 1080p codificados en {:?} ({fps:.1} fps, {total_packets} paquetes)", elapsed);
        assert!(total_packets >= 55, "se esperaban casi todos los 60 paquetes, llegaron {total_packets}");
        assert!(saw_keyframe, "debe emitir al menos un fotograma clave");
    }
}
