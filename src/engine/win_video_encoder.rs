// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Codificador H.264 para Windows:
//! 1. Media Foundation por hardware (NVENC / Intel QuickSync / AMD AMF) — High Profile + BT.709.
//! 2. Media Foundation MFT de Microsoft (High Profile + BT.709).
//! 3. Respaldo por software con OpenH264 en perfil de máxima calidad y contenido de pantalla.

use super::flv::{self, MediaPacket};
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::{Context as _, Result, bail};
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, SpsPpsStrategy,
    UsageType, VuiConfig,
};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use win::h264::{H264Config as MfConfig, H264Profile as MfProfile, MfH264Encoder};

/// Para qué hace falta un keyframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    /// Un destino o una grabación empieza (o se resincroniza): en el siguiente frame.
    Now,
    /// Un destino descartó frames por congestión. Basta el siguiente GOP.
    Recovery,
}

/// Pide un keyframe en la pista indicada (`None`: todas).
pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

enum Backend {
    MediaFoundation(MfH264Encoder),
    OpenH264(Encoder),
}

pub struct WinH264Encoder {
    backend: Backend,
    width: u32,
    height: u32,
    config: Vec<u8>,
    force_keyframe: Arc<AtomicBool>,
    pub hardware: bool,
    pub backend_name: String,
    pub kind: EncoderKind,
}

impl WinH264Encoder {
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        keyframe_sec: u32,
        kind: EncoderKind,
        profile: H264Profile,
        rate_control: RateControl,
    ) -> Result<Self> {
        let prefer_hw = kind != EncoderKind::H264Software;
        let mf_profile = match profile {
            H264Profile::Baseline => MfProfile::Baseline,
            H264Profile::Main => MfProfile::Main,
            H264Profile::High => MfProfile::High,
        };
        let mf_cfg = MfConfig {
            width,
            height,
            fps: fps.max(1),
            bitrate_bps: bitrate_kbps.clamp(500, 50_000) * 1000,
            keyframe_sec: keyframe_sec.max(1),
            profile: mf_profile,
            cbr: rate_control == RateControl::Cbr,
            prefer_hardware: prefer_hw,
        };

        // En pruebas headless evitamos abrir hardware GPU real para mantener velocidad y determinismo.
        if !cfg!(test) {
            match MfH264Encoder::new(&mf_cfg) {
                Ok(mf) => {
                    let hardware = mf.hardware;
                    let name = mf.name.clone();
                    let actual_kind = if hardware { EncoderKind::H264Hardware } else { EncoderKind::H264Software };
                    log::info!(
                        "Codificador H.264 activo: {name} (hardware={hardware}, {width}×{height}@{fps}fps, {bitrate_kbps} kbps, {profile:?})"
                    );
                    return Ok(Self {
                        backend: Backend::MediaFoundation(mf),
                        width,
                        height,
                        config: Vec::new(),
                        force_keyframe: Arc::new(AtomicBool::new(true)),
                        hardware,
                        backend_name: name,
                        kind: actual_kind,
                    });
                }
                Err(err) => {
                    log::warn!("Media Foundation H.264 no disponible ({err}); usando OpenH264 de alta calidad");
                }
            }
        }

        let gop = (fps.max(1) * keyframe_sec.max(1)).max(fps.max(1));
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_kbps.clamp(500, 25_000) * 1000))
            .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .intra_frame_period(IntraFramePeriod::from_num_frames(gop))
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .complexity(Complexity::High)
            .usage_type(UsageType::ScreenContentRealTime)
            .vui(VuiConfig::bt709());
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), cfg)
            .context("No se pudo crear el codificador H.264")?;
        Ok(Self {
            backend: Backend::OpenH264(encoder),
            width,
            height,
            config: Vec::new(),
            force_keyframe: Arc::new(AtomicBool::new(true)),
            hardware: false,
            backend_name: "OpenH264 (alta calidad)".into(),
            kind: EncoderKind::H264Software,
        })
    }

    pub fn requester(&self) -> KeyframeRequester {
        let flag = self.force_keyframe.clone();
        Arc::new(move |_, need| {
            if need == KeyframeNeed::Now {
                flag.store(true, Ordering::Relaxed);
            }
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn encode(&mut self, bgra: &[u8], width: u32, height: u32, ts_ms: u32) -> Result<Vec<MediaPacket>> {
        if width != self.width || height != self.height {
            bail!("Tamaño de cuadro inesperado ({width}×{height} != {}×{})", self.width, self.height);
        }
        let force_idr = self.force_keyframe.swap(false, Ordering::Relaxed);

        match &mut self.backend {
            Backend::MediaFoundation(mf) => {
                let frames = mf.encode_bgra(bgra, force_idr).context("Falló Media Foundation H.264")?;
                let mut packets = Vec::new();
                for frame in frames {
                    let (mut sps, mut pps, mut nalus, mut keyframe) = (None, None, Vec::new(), frame.keyframe);
                    for nal in split_annex_b(&frame.data) {
                        match nal.first().map(|b| b & 0x1F) {
                            Some(7) => sps = Some(nal.to_vec()),
                            Some(8) => pps = Some(nal.to_vec()),
                            Some(kind) => {
                                keyframe |= kind == 5;
                                nalus.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                                nalus.extend_from_slice(nal);
                            }
                            None => {}
                        }
                    }
                    if let (Some(sps), Some(pps)) = (sps, pps) {
                        let config = decoder_config(&sps, &pps)?;
                        if config != self.config {
                            packets.push(flv::video_sequence_header_track(&config, false, 0));
                            self.config = config;
                        }
                    }
                    if !nalus.is_empty() {
                        let video = flv::video_frame_track(nalus.len(), keyframe, ts_ms, 0, false, 0, |body| {
                            body.extend_from_slice(&nalus);
                            true
                        });
                        packets.push(video.context("Cuadro demasiado grande para FLV")?);
                    }
                }
                Ok(packets)
            }
            Backend::OpenH264(encoder) => {
                if force_idr {
                    encoder.force_intra_frame();
                }
                let yuv = YUVBuffer::from_bgra8_source(BgraSliceU8::new(bgra, (width as usize, height as usize)));
                let stream = encoder.encode(&yuv).context("Falló la codificación H.264")?;
                let (mut sps, mut pps, mut nalus, mut keyframe) = (None, None, Vec::new(), false);
                for layer in (0..stream.num_layers()).filter_map(|i| stream.layer(i)) {
                    for nal in (0..layer.nal_count()).filter_map(|i| layer.nal_unit(i)) {
                        let nal = strip_start_code(nal);
                        match nal.first().map(|byte| byte & 0x1F) {
                            Some(7) => sps = Some(nal.to_vec()),
                            Some(8) => pps = Some(nal.to_vec()),
                            Some(kind) => {
                                keyframe |= kind == 5;
                                nalus.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                                nalus.extend_from_slice(nal);
                            }
                            None => {}
                        }
                    }
                }
                let mut packets = Vec::new();
                if let (Some(sps), Some(pps)) = (sps, pps) {
                    let config = decoder_config(&sps, &pps)?;
                    if config != self.config {
                        packets.push(flv::video_sequence_header_track(&config, false, 0));
                        self.config = config;
                    }
                }
                if !nalus.is_empty() {
                    let video = flv::video_frame_track(nalus.len(), keyframe, ts_ms, 0, false, 0, |body| {
                        body.extend_from_slice(&nalus);
                        true
                    });
                    packets.push(video.context("Cuadro demasiado grande para FLV")?);
                }
                Ok(packets)
            }
        }
    }
}

/// Divide un flujo H.264 Annex B (códigos de inicio `00 00 01` o `00 00 00 01`) en sus NALUs.
fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut nalus = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let payload_start = starts[idx].1;
        let payload_end = starts.get(idx + 1).map_or(data.len(), |s| s.0);
        if payload_start < payload_end {
            nalus.push(&data[payload_start..payload_end]);
        }
    }
    nalus
}

fn strip_start_code(nal: &[u8]) -> &[u8] {
    nal.strip_prefix(&[0, 0, 0, 1]).or_else(|| nal.strip_prefix(&[0, 0, 1])).unwrap_or(nal)
}

fn decoder_config(sps: &[u8], pps: &[u8]) -> Result<Vec<u8>> {
    if sps.len() < 4 {
        bail!("SPS incompleto");
    }
    let mut config = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    config.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    config.extend_from_slice(sps);
    config.push(1);
    config.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    config.extend_from_slice(pps);
    Ok(config)
}
