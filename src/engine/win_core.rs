// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Núcleo del motor para Windows: hilo de composición (Horizontal y Vertical),
//! capturas WGC, audio WASAPI con `Mixer` + AAC, multistream RTMP/RTMPS
//! (`Broadcaster`) y grabación MP4 (`Recorder`).

use super::audio::{Mixer, SAMPLE_RATE};
use super::enhanced::EnhancedState;
use super::flv::{self, MediaPacket, StreamInfo};
use super::gpu::{EncoderStatus, GpuStats, Renderer};
use super::output::{BroadcastOptions, Broadcaster, DestState, Headers, OutputWorkers};
use super::recorder::Recorder;
use super::sys::PixelBuffer;
use super::compositor::WinCompositor;
use super::lower_third::{Poses, scrolls};
use super::devices::{CameraCapture, CapturedFrame, FrameCell, WinAudioCapture, WinAudioMonitor, WinCapture};
use super::media::VideoPlayer;
use super::video_encoder::WinH264Encoder;
use crate::config::{
    AudioSettings, Canvas, ChatHighlight, ChatMessage, Config, Destination, EncoderKind, Scene, Source, SourceKind,
    TransitionKind, TransitionSettings, TwitchAlert, VideoSettings,
};
use crate::i18n::tr;
use anyhow::{Result, bail};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct DestStats {
    pub id: u64,
    pub state: Option<DestState>,
    pub kbps: u32,
    pub dropped_frames: u64,
    pub total_frames: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Levels {
    pub mic: (f32, f32),
    pub system: (f32, f32),
    pub master: (f32, f32),
    pub mic_live: bool,
    pub system_live: bool,
    pub mic_clipping: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasBitrate {
    pub canvas: Canvas,
    pub current: u32,
    pub target: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub render_fps: f32,
    pub streaming: bool,
    pub recording: bool,
    pub stream_secs: u64,
    pub record_secs: u64,
    pub frames_encoded: u64,
    pub frames_lagged: u64,
    pub frames_failed: u64,
    pub total_kbps: u32,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub record_bytes: u64,
    pub record_error: Option<String>,
    pub cpu_percent: f32,
    pub mem_mb: f32,
    pub gpu: GpuStats,
    pub encoders: Vec<EncoderStatus>,
    pub enhanced: Option<EnhancedState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHealth {
    Missing,
    Black,
    Ok,
}

fn ix(canvas: Canvas) -> usize {
    match canvas {
        Canvas::Main => 0,
        Canvas::Vertical => 1,
    }
}

/// Máximo lado largo en codificación: permite 1080p completo (1920×1080 / 1080×1920)
/// y hasta 1440p/4K según la configuración elegida por el usuario.
const MAX_ENCODE_LONG_EDGE: u32 = 3840;

fn encode_dimensions(canvas: (u32, u32)) -> (u32, u32) {
    let (w, h) = (canvas.0.max(2), canvas.1.max(2));
    let long = w.max(h);
    if long <= MAX_ENCODE_LONG_EDGE {
        return (w & !1, h & !1);
    }
    let scale = MAX_ENCODE_LONG_EDGE as f64 / long as f64;
    let ow = ((w as f64 * scale).round() as u32).max(2) & !1;
    let oh = ((h as f64 * scale).round() as u32).max(2) & !1;
    (ow, oh)
}

#[derive(Default)]
struct Hub {
    headers: Mutex<Headers>,
    broadcaster: RwLock<Option<Broadcaster>>,
    recorder: RwLock<Option<Recorder>>,
}

impl Hub {
    fn push(&self, pkt: &MediaPacket) {
        if pkt.header {
            self.headers.lock().update(pkt);
        }
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.push(pkt);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            r.push(pkt);
        }
    }

    fn idle(&self) -> bool {
        self.broadcaster.read().is_none() && self.recorder.read().is_none()
    }

    fn sync_headers(&self) {
        let headers = self.headers.lock().clone();
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.adopt_headers(&headers);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            for pkt in headers.video.iter().chain(&headers.audio) {
                r.push(pkt);
            }
        }
    }
}

#[derive(Default)]
struct AudioFanout {
    hubs: RwLock<Vec<Arc<Hub>>>,
    header: Mutex<Option<MediaPacket>>,
}

impl AudioFanout {
    fn push(&self, pkt: MediaPacket) {
        if pkt.track != 0 {
            for hub in self.hubs.read().iter() {
                if let Some(b) = hub.broadcaster.read().as_ref() {
                    b.push(&pkt);
                }
            }
            return;
        }
        if pkt.header {
            *self.header.lock() = Some(pkt.clone());
        }
        for hub in self.hubs.read().iter() {
            hub.push(&pkt);
        }
    }

    fn add(&self, hub: &Arc<Hub>) {
        let mut hubs = self.hubs.write();
        if let Some(header) = self.header.lock().clone() {
            hub.push(&header);
        }
        hubs.push(hub.clone());
    }

    fn remove(&self, hub: &Arc<Hub>) {
        self.hubs.write().retain(|h| !Arc::ptr_eq(h, hub));
    }
}

struct Pipeline {
    encoder: Mutex<WinH264Encoder>,
    hub: Arc<Hub>,
    info: StreamInfo,
    bitrate_kbps: u32,
    hardware: bool,
    encoder_name: String,
    encoder_kind: EncoderKind,
}

struct Session {
    pipelines: [Option<Arc<Pipeline>>; 2],
    audio: Arc<AudioFanout>,
    started: Instant,
}

#[derive(Clone)]
struct Transition {
    from_scene: Arc<Scene>,
    started: Instant,
    duration: Duration,
    kind: TransitionKind,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum CaptureId {
    Display { id: u32, uuid: String, cursor: bool },
    Window(u32),
    Video(String),
    Camera(String),
}

struct ActiveCapture {
    key: CaptureId,
    slot: FrameCell,
    handle: CaptureHandle,
}

/// Mantiene viva la captura o la reproducción; al soltarlo se detiene.
enum CaptureHandle {
    Screen(#[allow(dead_code)] WinCapture),
    Video(VideoPlayer),
    Camera(CameraCapture),
}

struct Inner {
    scene: Mutex<Arc<Scene>>,
    scene_version: AtomicU64,
    video: Mutex<VideoSettings>,
    vertical: Mutex<Option<(u32, u32)>>,
    transition: Mutex<TransitionSettings>,
    active_transition: Mutex<Option<Transition>>,
    preview_canvases: Mutex<Vec<Canvas>>,
    preview_sizes: [Mutex<(u32, u32)>; 2],
    preview_frames: [Mutex<Option<PixelBuffer>>; 2],
    /// Modo estudio: la escena que se edita sin salir en directo (la de `scene` es el programa).
    studio: Mutex<Option<Arc<Scene>>>,
    /// En modo estudio, el preview del programa (el de `preview_frames[0]` es la escena editada).
    program_frame: Mutex<Option<PixelBuffer>>,
    chat_rects: [Mutex<Option<(f32, f32, f32, f32)>>; 2],
    native_sizes: Mutex<HashMap<u64, (f32, f32)>>,
    chat_messages: Mutex<Arc<Vec<ChatMessage>>>,
    chat_highlight: Mutex<Option<Arc<ChatHighlight>>>,
    twitch_alert: Mutex<Option<Arc<TwitchAlert>>>,
    captures: Mutex<HashMap<u64, ActiveCapture>>,
    compositor: Mutex<WinCompositor>,
    mixer: Arc<Mixer>,
    audio_settings: Mutex<AudioSettings>,
    mic_capture: Mutex<Option<WinAudioCapture>>,
    sys_capture: Mutex<Option<WinAudioCapture>>,
    /// Escucha local del audio de los vídeos (ver `AudioSettings::monitor`).
    monitor: Mutex<Option<WinAudioMonitor>>,
    workers: OutputWorkers,
    session: Mutex<Option<Session>>,
    stream_started: Mutex<Option<Instant>>,
    record_started: Mutex<Option<Instant>>,
    last_record_error: Mutex<Option<String>>,
    render_fps: AtomicU32,
    frames_encoded: AtomicU64,
    frames_lagged: AtomicU64,
    frames_failed: AtomicU64,
    preview_seen_ns: AtomicU64,
    running: AtomicBool,
    preview_tx: async_channel::Sender<()>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    pub fn new(config: &Config) -> (Self, async_channel::Receiver<()>) {
        let (preview_tx, preview_rx) = async_channel::bounded(1);
        let mixer = Mixer::start();
        let scene = Arc::new(config.active_scene().clone());
        let vertical = config.vertical.enabled.then_some((config.vertical.width, config.vertical.height));
        let inner = Arc::new(Inner {
            scene: Mutex::new(scene),
            scene_version: AtomicU64::new(1),
            video: Mutex::new(config.video.clone()),
            vertical: Mutex::new(vertical),
            transition: Mutex::new(config.transition),
            active_transition: Mutex::new(None),
            preview_canvases: Mutex::new(vec![Canvas::Main]),
            preview_sizes: [Mutex::new((960, 540)), Mutex::new((360, 640))],
            preview_frames: [Mutex::new(None), Mutex::new(None)],
            studio: Mutex::new(None),
            program_frame: Mutex::new(None),
            chat_rects: [Mutex::new(None), Mutex::new(None)],
            native_sizes: Mutex::new(HashMap::new()),
            chat_messages: Mutex::new(Arc::new(Vec::new())),
            chat_highlight: Mutex::new(None),
            twitch_alert: Mutex::new(None),
            captures: Mutex::new(HashMap::new()),
            compositor: Mutex::new(WinCompositor::default()),
            mixer,
            audio_settings: Mutex::new(config.audio.clone()),
            mic_capture: Mutex::new(None),
            sys_capture: Mutex::new(None),
            monitor: Mutex::new(None),
            workers: OutputWorkers::default(),
            session: Mutex::new(None),
            stream_started: Mutex::new(None),
            record_started: Mutex::new(None),
            last_record_error: Mutex::new(None),
            render_fps: AtomicU32::new(0),
            frames_encoded: AtomicU64::new(0),
            frames_lagged: AtomicU64::new(0),
            frames_failed: AtomicU64::new(0),
            preview_seen_ns: AtomicU64::new(super::sys::now_ns()),
            running: AtomicBool::new(true),
            preview_tx,
        });
        let engine = Self { inner };
        engine.apply_audio(&config.audio);
        engine.sync_captures();
        #[cfg(not(test))]
        engine.spawn_render_loop();
        (engine, preview_rx)
    }

    /// En las pruebas el bucle no arranca solo: las que necesitan imagen lo piden.
    #[cfg(test)]
    pub fn start_rendering_for_tests(&self) {
        self.spawn_render_loop();
    }

    fn spawn_render_loop(&self) {
        let inner = self.inner.clone();
        let _ = std::thread::Builder::new().name("midulive-render".into()).spawn(move || {
            let mut state = RenderState::default();
            let mut fps_window_start = Instant::now();
            let mut fps_frames = 0u32;
            let mut origin = Instant::now();
            let mut tick = 0u64;
            let mut last_fps = 0u32;

            while inner.running.load(Ordering::Relaxed) {
                let video = inner.video.lock().clone();
                let fps = video.fps.clamp(15, 60);
                if fps != last_fps {
                    origin = Instant::now();
                    tick = 0;
                    last_fps = fps;
                }
                let step_start = Instant::now();

                render_step(&inner, &video, &mut state, tick);

                fps_frames += 1;
                let elapsed = fps_window_start.elapsed();
                if elapsed >= Duration::from_secs(1) {
                    let measured = fps_frames as f32 / elapsed.as_secs_f32();
                    inner.render_fps.store(measured.to_bits(), Ordering::Relaxed);
                    fps_frames = 0;
                    fps_window_start = Instant::now();
                }

                // Reloj de rejilla fija: evita deriva y mantiene 30.0 / 60.0 fps exactos.
                tick += 1;
                let next_deadline = origin + Duration::from_nanos(tick * 1_000_000_000 / u64::from(fps));
                let now = Instant::now();
                if let Some(wait) = next_deadline.checked_duration_since(now) {
                    std::thread::sleep(wait);
                } else {
                    if step_start.elapsed() > Duration::from_nanos(2_000_000_000 / u64::from(fps)) {
                        inner.frames_lagged.fetch_add(1, Ordering::Relaxed);
                    }
                    let behind = now.saturating_duration_since(next_deadline);
                    if behind > Duration::from_millis(100) {
                        origin = now;
                        tick = 0;
                    }
                }
            }
        });
    }

    fn sync_captures(&self) {
        let scene = self.inner.scene.lock().clone();
        let studio = self.inner.studio.lock().clone();
        // En modo estudio también se capturan las fuentes de la escena que se edita.
        let all_sources: Vec<&Source> = scene.sources.iter().chain(studio.iter().flat_map(|s| s.sources.iter())).collect();
        let mut wanted: HashMap<u64, CaptureId> = HashMap::new();
        for source in all_sources.iter().copied() {
            match &source.kind {
                SourceKind::Display { display_id, uuid, show_cursor } => {
                    wanted.insert(
                        source.id,
                        CaptureId::Display { id: *display_id, uuid: uuid.clone().unwrap_or_default(), cursor: *show_cursor },
                    );
                }
                SourceKind::Window { window_id, .. } => {
                    wanted.insert(source.id, CaptureId::Window(*window_id));
                }
                SourceKind::Video { path, .. } => {
                    wanted.insert(source.id, CaptureId::Video(path.clone()));
                }
                SourceKind::Camera { device_id } => {
                    wanted.insert(source.id, CaptureId::Camera(device_id.clone()));
                }
                _ => {}
            }
        }
        let fps = self.inner.video.lock().fps.clamp(15, 60);
        let mut caps = self.inner.captures.lock();
        caps.retain(|id, active| wanted.get(id) == Some(&active.key));
        for (id, key) in wanted {
            if caps.contains_key(&id) {
                continue;
            }
            let started = match &key {
                CaptureId::Display { id, uuid, cursor } => WinCapture::display(*id, uuid, *cursor).map(CaptureHandle::Screen),
                CaptureId::Window(wid) => WinCapture::window(*wid).map(CaptureHandle::Screen),
                CaptureId::Video(path) => Ok(CaptureHandle::Video(VideoPlayer::start(path, &self.inner.mixer, true, false))),
                CaptureId::Camera(device) => Ok(CaptureHandle::Camera(CameraCapture::start(device, fps))),
            };
            match started {
                Ok(handle) => {
                    let slot = match &handle {
                        CaptureHandle::Screen(capture) => capture.slot.clone(),
                        CaptureHandle::Video(player) => player.slot.clone(),
                        CaptureHandle::Camera(camera) => camera.slot.clone(),
                    };
                    caps.insert(id, ActiveCapture { key, slot, handle });
                }
                Err(err) => log::warn!("No se pudo iniciar la captura ({id}): {err}"),
            }
        }
        // Repetir y silenciar cambian sin reiniciar la reproducción. Lo que sólo
        // está en la escena editada (modo estudio) no suena: no sale en directo.
        for source in all_sources.iter().copied() {
            if let (SourceKind::Video { looping, muted, .. }, Some(active)) = (&source.kind, caps.get(&source.id))
                && let CaptureHandle::Video(player) = &active.handle
            {
                let live = scene.sources.iter().any(|s| s.id == source.id);
                player.set_options(*looping, *muted || !source.visible || !live);
            }
        }
    }

    pub fn mixer(&self) -> &Arc<Mixer> {
        &self.inner.mixer
    }

    pub fn set_chat_messages(&self, messages: Vec<ChatMessage>) {
        *self.inner.chat_messages.lock() = Arc::new(messages);
        self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn chat_messages(&self) -> Arc<Vec<ChatMessage>> {
        self.inner.chat_messages.lock().clone()
    }

    pub fn set_chat_highlight(&self, chat: Option<ChatHighlight>) {
        *self.inner.chat_highlight.lock() = chat.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_twitch_alert(&self, alert: Option<TwitchAlert>) {
        *self.inner.twitch_alert.lock() = alert.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_scene(&self, scene: &Scene) {
        // Modo estudio: la escena elegida va a la vista previa. Si es la misma
        // que está en directo, sus cambios también salen (como en OBS).
        {
            let mut studio = self.inner.studio.lock();
            if studio.is_some() {
                *studio = Some(Arc::new(scene.clone()));
                drop(studio);
                let live = self.inner.scene.lock().id == scene.id;
                if live {
                    *self.inner.scene.lock() = Arc::new(scene.clone());
                }
                self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
                self.sync_captures();
                return;
            }
        }
        self.switch_program(scene);
    }

    /// Pone `scene` en directo, con la transición configurada si cambia de escena.
    fn switch_program(&self, scene: &Scene) {
        let prev = self.inner.scene.lock().clone();
        if prev.id != scene.id {
            let t = *self.inner.transition.lock();
            if t.kind != TransitionKind::Cut && t.duration_ms > 0 {
                *self.inner.active_transition.lock() = Some(Transition {
                    from_scene: prev,
                    started: Instant::now(),
                    duration: Duration::from_millis(u64::from(t.duration_ms)),
                    kind: t.kind,
                });
            } else {
                *self.inner.active_transition.lock() = None;
            }
        }
        *self.inner.scene.lock() = Arc::new(scene.clone());
        self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
        self.sync_captures();
    }

    /// Activa o quita el modo estudio. Al activarlo, la vista previa empieza con
    /// la escena en directo; al quitarlo, sigue en directo la del programa.
    pub fn set_studio(&self, on: bool) {
        {
            let mut studio = self.inner.studio.lock();
            if on == studio.is_some() {
                return;
            }
            *studio = on.then(|| self.inner.scene.lock().clone());
        }
        *self.inner.program_frame.lock() = None;
        *self.inner.preview_frames[0].lock() = None;
        self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
        self.sync_captures();
    }

    pub fn studio_supported(&self) -> bool {
        true
    }

    /// Escuchar el audio de los vídeos en los altavoces.
    pub fn monitor_supported(&self) -> bool {
        true
    }

    pub fn studio(&self) -> bool {
        self.inner.studio.lock().is_some()
    }

    /// Modo estudio: pasa la escena de la vista previa al directo con la transición.
    pub fn studio_transition(&self) {
        let Some(preview) = self.inner.studio.lock().clone() else { return };
        self.switch_program(&preview);
    }

    /// Id de la escena que está en directo.
    pub fn program_scene_id(&self) -> u64 {
        self.inner.scene.lock().id
    }

    /// Modo estudio: lo que está saliendo en directo (lienzo horizontal).
    pub fn program_frame(&self) -> Option<PixelBuffer> {
        self.inner.program_frame.lock().clone()
    }

    pub fn set_source_geometry(&self, id: u64, canvas: Canvas, rect: crate::config::Rect, crop: crate::config::Crop) {
        let update = |slot: &mut Arc<Scene>| {
            let mut scene = (**slot).clone();
            let Some(source) = scene.sources.iter_mut().find(|s| s.id == id) else { return false };
            let visible = source.layout(canvas).visible;
            source.set_layout(canvas, crate::config::Layout { x: rect.0, y: rect.1, w: rect.2, h: rect.3, crop, visible });
            *slot = Arc::new(scene);
            true
        };
        let mut changed = update(&mut self.inner.scene.lock());
        if let Some(studio) = self.inner.studio.lock().as_mut() {
            changed |= update(studio);
        }
        if changed {
            self.inner.scene_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn set_scenes(&self, _scenes: &[Scene]) {}

    pub fn set_transition(&self, transition: TransitionSettings) {
        *self.inner.transition.lock() = transition;
    }

    pub fn in_transition(&self) -> bool {
        self.inner.active_transition.lock().is_some()
    }

    pub fn set_video(&self, video: &VideoSettings) {
        *self.inner.video.lock() = video.clone();
    }

    pub fn set_vertical(&self, size: Option<(u32, u32)>) {
        *self.inner.vertical.lock() = size;
    }

    pub fn set_preview_canvases(&self, canvases: &[Canvas]) {
        *self.inner.preview_canvases.lock() = canvases.to_vec();
    }

    pub fn restart_capture(&self, kind: &SourceKind) {
        let target_ids: Vec<u64> = self
            .inner
            .scene
            .lock()
            .sources
            .iter()
            .filter(|s| &s.kind == kind)
            .map(|s| s.id)
            .collect();
        {
            let mut caps = self.inner.captures.lock();
            for id in target_ids {
                caps.remove(&id);
            }
        }
        self.sync_captures();
    }

    pub fn apply_audio(&self, audio: &AudioSettings) {
        *self.inner.audio_settings.lock() = audio.clone();
        self.inner.mixer.mic.set_volume(audio.mic_volume);
        self.inner.mixer.mic.set_muted(audio.mic_muted);
        self.inner.mixer.mic.set_voice_processing(audio.voice_processing);
        self.inner.mixer.system.set_volume(audio.system_volume);
        self.inner.mixer.system.set_muted(audio.system_muted);

        // En tests no abrimos dispositivos reales del sistema.
        #[cfg(not(test))]
        {
            let want_mic = audio.mic_device.as_deref();
            let mut mic_guard = self.inner.mic_capture.lock();
            if audio.mic_enabled {
                let needs_mic = match (&*mic_guard, want_mic) {
                    (None, _) => true,
                    (Some(cap), Some(wanted)) => cap.device_name != wanted,
                    (Some(_), None) => false,
                };
                if needs_mic {
                    *mic_guard = None;
                    match WinAudioCapture::microphone(want_mic, self.inner.mixer.mic.clone()) {
                        Ok(cap) => *mic_guard = Some(cap),
                        Err(err) => log::warn!("Micrófono WASAPI: {err}"),
                    }
                }
            } else {
                *mic_guard = None;
            }
            let mut sys_guard = self.inner.sys_capture.lock();
            if audio.system_enabled {
                if sys_guard.is_none() {
                    match WinAudioCapture::system_audio(self.inner.mixer.system.clone()) {
                        Ok(cap) => *sys_guard = Some(cap),
                        Err(err) => log::warn!("Audio del sistema WASAPI: {err}"),
                    }
                }
            } else {
                *sys_guard = None;
            }
            let mut monitor = self.inner.monitor.lock();
            if audio.monitor != monitor.is_some() {
                *monitor = None;
                self.inner.mixer.set_monitor(None);
                if audio.monitor {
                    let buffer = Arc::new(super::audio::MonitorBuffer::default());
                    match WinAudioMonitor::start(buffer.clone()) {
                        Ok(output) => {
                            *monitor = Some(output);
                            self.inner.mixer.set_monitor(Some(buffer));
                        }
                        Err(err) => log::warn!("Escucha local: {err}"),
                    }
                }
            }
        }
    }

    pub fn check_audio_devices(&self) {
        #[cfg(not(test))]
        {
            let settings = self.inner.audio_settings.lock().clone();
            if settings.mic_enabled {
                let mut mic_guard = self.inner.mic_capture.lock();
                // La consulta va en otro hilo: no debe reabrir nada si ya se está cerrando.
                if mic_guard.is_none() && self.inner.running.load(Ordering::Relaxed) {
                    if let Ok(cap) = WinAudioCapture::microphone(settings.mic_device.as_deref(), self.inner.mixer.mic.clone()) {
                        *mic_guard = Some(cap);
                    }
                }
            }
            if settings.system_enabled {
                let mut sys_guard = self.inner.sys_capture.lock();
                if sys_guard.is_none() && self.inner.running.load(Ordering::Relaxed) {
                    if let Ok(cap) = WinAudioCapture::system_audio(self.inner.mixer.system.clone()) {
                        *sys_guard = Some(cap);
                    }
                }
            }
        }
    }

    pub fn frame_health(&self, scene: &Scene) -> Vec<(u64, FrameHealth)> {
        let caps = self.inner.captures.lock();
        let mut out = Vec::new();
        for source in &scene.sources {
            if matches!(source.kind, SourceKind::Display { .. } | SourceKind::Window { .. }) {
                let health = match caps.get(&source.id).and_then(|c| c.slot.lock().clone()) {
                    None => FrameHealth::Missing,
                    Some(f) => {
                        let pb = PixelBuffer { width: f.width, height: f.height, pixels: f.pixels, generation: f.generation };
                        if super::sys::is_black(&pb) { FrameHealth::Black } else { FrameHealth::Ok }
                    }
                };
                out.push((source.id, health));
            }
        }
        out
    }

    pub fn preview_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        self.inner.preview_frames[ix(canvas)].lock().clone()
    }

    pub fn set_preview_size(&self, canvas: Canvas, width: u32, height: u32) {
        if width >= 16 && height >= 16 {
            // La vista previa se mantiene ligera (máx. 960 px) para no frenar la UI ni
            // la emisión; la codificación siempre usa la resolución completa (1080p/4K).
            let max_edge = 960u32;
            let long = width.max(height);
            let (w, h) = if long > max_edge {
                let s = max_edge as f64 / long as f64;
                (((width as f64 * s).round() as u32).max(2) & !1, ((height as f64 * s).round() as u32).max(2) & !1)
            } else {
                (width & !1, height & !1)
            };
            *self.inner.preview_sizes[ix(canvas)].lock() = (w.max(2), h.max(2));
        }
    }

    pub fn preview_seen(&self) {
        self.inner.preview_seen_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    }

    pub fn preview_visible(&self) -> bool {
        super::sys::now_ns().saturating_sub(self.inner.preview_seen_ns.load(Ordering::Relaxed)) < 2_000_000_000
    }

    pub fn chat_rect(&self, canvas: Canvas) -> Option<(f32, f32, f32, f32)> {
        *self.inner.chat_rects[ix(canvas)].lock()
    }

    pub fn native_size(&self, source_id: u64) -> Option<(f32, f32)> {
        if let Some(size) = self.inner.native_sizes.lock().get(&source_id).copied() {
            return Some(size);
        }
        let scene = self.inner.scene.lock().clone();
        let source = scene.sources.iter().find(|s| s.id == source_id)?;
        match &source.kind {
            SourceKind::Image { path } => self.inner.compositor.lock().image_size(path),
            SourceKind::Countdown(c) => super::compositor::countdown_size(c),
            _ => None,
        }
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.stream_started.lock().is_some()
    }

    pub fn is_recording(&self) -> bool {
        self.inner.record_started.lock().is_some()
    }

    fn ensure_pipeline(
        session: &mut Session,
        canvas: Canvas,
        config: &Config,
    ) -> Result<Arc<Pipeline>> {
        if let Some(existing) = &session.pipelines[ix(canvas)] {
            return Ok(existing.clone());
        }
        let (cw, ch) = config.canvas_size(canvas);
        let (width, height) = encode_dimensions((cw, ch));
        let fps = config.video.fps.clamp(15, 60);
        let bitrate_kbps = match canvas {
            Canvas::Main => config.output.video_bitrate_kbps.clamp(1000, 50_000),
            Canvas::Vertical => config.vertical.bitrate_kbps.clamp(1000, 20_000),
        };
        let encoder = WinH264Encoder::new(
            width,
            height,
            fps,
            bitrate_kbps,
            config.output.keyframe_interval_sec,
            config.output.encoder,
            config.output.profile,
            config.output.rate_control,
        )?;
        let hardware = encoder.hardware;
        let encoder_name = encoder.backend_name.clone();
        let encoder_kind = encoder.kind;
        let hub = Arc::new(Hub::default());
        session.audio.add(&hub);
        let info = StreamInfo {
            width,
            height,
            fps,
            video_kbps: bitrate_kbps,
            audio_kbps: config.output.audio_bitrate_kbps,
            hevc: false,
        };
        let pipeline = Arc::new(Pipeline {
            encoder: Mutex::new(encoder),
            hub,
            info,
            bitrate_kbps,
            hardware,
            encoder_name,
            encoder_kind,
        });
        session.pipelines[ix(canvas)] = Some(pipeline.clone());
        Ok(pipeline)
    }

    fn ensure_session<'a>(
        guard: &'a mut Option<Session>,
        mixer: &Arc<Mixer>,
        config: &Config,
    ) -> Result<&'a mut Session> {
        if guard.is_none() {
            let audio = Arc::new(AudioFanout::default());
            let audio_sink = audio.clone();
            let started = mixer.start_encoding(config.output.audio_bitrate_kbps, Box::new(move |pkt| audio_sink.push(pkt)))?;
            *guard = Some(Session { pipelines: [None, None], audio, started });
        }
        Ok(guard.as_mut().unwrap())
    }

    fn cleanup_session_if_idle(&self, guard: &mut Option<Session>) {
        if let Some(session) = guard.as_mut() {
            for slot in &mut session.pipelines {
                if slot.as_ref().is_some_and(|p| p.hub.idle()) {
                    if let Some(p) = slot.take() {
                        session.audio.remove(&p.hub);
                    }
                }
            }
            if session.pipelines.iter().all(Option::is_none) {
                self.inner.mixer.stop_encoding();
                *guard = None;
            }
        }
    }

    pub fn start_stream(&self, config: &Config) -> Result<()> {
        let active: Vec<Destination> = config
            .destinations
            .iter()
            .filter(|d| d.enabled && d.is_configured())
            .map(Destination::for_stream)
            .collect();
        if active.is_empty() {
            bail!("{}", tr("No hay ningún destino activo con clave configurada", "No active destination with a stream key configured"));
        }
        let mut session_guard = self.inner.session.lock();
        let session = Self::ensure_session(&mut session_guard, &self.inner.mixer, config)?;
        // Si algún destino pide audio a 44,1 kHz (p. ej. Instagram), arrancamos ese codificador extra.
        let mut extra_rates: Vec<u32> = active.iter().map(|d| d.platform.audio_rate()).filter(|&r| r != SAMPLE_RATE).collect();
        extra_rates.sort_unstable();
        extra_rates.dedup();
        for rate in extra_rates {
            let audio_sink = session.audio.clone();
            let _ = self.inner.mixer.add_rate(rate, config.output.audio_bitrate_kbps, Box::new(move |pkt| audio_sink.push(pkt)));
        }

        for canvas in [Canvas::Main, Canvas::Vertical] {
            let dests: Vec<Destination> = active.iter().filter(|d| config.dest_canvas(d) == canvas).cloned().collect();
            if dests.is_empty() {
                continue;
            }
            let pipeline = Self::ensure_pipeline(session, canvas, config)?;
            let mut headers = pipeline.hub.headers.lock().clone();
            if headers.metadata.is_none() {
                headers.metadata = Some(flv::metadata_packet(&pipeline.info));
            }
            let req = pipeline.encoder.lock().requester();
            let broadcaster = Broadcaster::start(
                self.inner.workers.clone(),
                &dests,
                BroadcastOptions { hevc: false, auto_reconnect: true, max_reconnect_attempts: None, video_tracks: 1 },
                headers,
                req,
            );
            *pipeline.hub.broadcaster.write() = Some(broadcaster);
            pipeline.hub.sync_headers();
        }
        *self.inner.stream_started.lock() = Some(Instant::now());
        Ok(())
    }

    pub fn add_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !dest.is_configured() {
            bail!("{}", tr("Falta la clave de emisión", "Stream key is missing"));
        }
        let mut session_guard = self.inner.session.lock();
        let Some(session) = session_guard.as_mut() else {
            return Ok(());
        };
        let canvas = config.dest_canvas(dest);
        let rate = dest.platform.audio_rate();
        if rate != SAMPLE_RATE {
            let audio_sink = session.audio.clone();
            let _ = self.inner.mixer.add_rate(rate, config.output.audio_bitrate_kbps, Box::new(move |pkt| audio_sink.push(pkt)));
        }
        let pipeline = Self::ensure_pipeline(session, canvas, config)?;
        let prepared = dest.for_stream();
        let mut b_guard = pipeline.hub.broadcaster.write();
        if let Some(b) = b_guard.as_mut() {
            b.add(&prepared);
        } else {
            let mut headers = pipeline.hub.headers.lock().clone();
            if headers.metadata.is_none() {
                headers.metadata = Some(flv::metadata_packet(&pipeline.info));
            }
            let req = pipeline.encoder.lock().requester();
            *b_guard = Some(Broadcaster::start(
                self.inner.workers.clone(),
                &[prepared],
                BroadcastOptions { hevc: false, auto_reconnect: true, max_reconnect_attempts: None, video_tracks: 1 },
                headers,
                req,
            ));
            drop(b_guard);
            pipeline.hub.sync_headers();
        }
        Ok(())
    }

    /// En pleno directo, pasa un destino al lienzo que dice ahora su ajuste
    /// (horizontal o vertical): deja el codificador del otro lienzo y se conecta
    /// al suyo. El resto sigue en directo y la emisión no se corta aunque sea el
    /// único destino. Devuelve `true` si lo movió.
    pub fn move_destination(&self, dest: &Destination, config: &Config) -> Result<bool> {
        let target = ix(config.dest_canvas(dest));
        {
            let mut guard = self.inner.session.lock();
            let Some(session) = guard.as_mut() else { return Ok(false) };
            let sending_on = session.pipelines.iter().position(|p| {
                p.as_ref().is_some_and(|p| {
                    p.hub.broadcaster.read().as_ref().is_some_and(|b| b.statuses().iter().any(|s| s.id == dest.id))
                })
            });
            match sending_on {
                // No se está emitiendo a él, o ya va por el lienzo correcto.
                None => return Ok(false),
                Some(current) if current == target => return Ok(false),
                Some(_) => {}
            }
            for pipeline in session.pipelines.iter().flatten() {
                let mut b_guard = pipeline.hub.broadcaster.write();
                if let Some(b) = b_guard.as_mut() {
                    b.remove(dest.id);
                    if b.is_empty()
                        && let Some(old) = b_guard.take()
                    {
                        old.stop();
                    }
                }
            }
            // Sin limpiar la sesión: `stream_started` sigue y el destino entra
            // enseguida en el otro lienzo.
        }
        log::info!("[{}] pasa al lienzo {:?} en pleno directo", dest.name, config.dest_canvas(dest));
        self.add_destination(dest, config)?;
        Ok(true)
    }

    /// Por qué lienzo se está emitiendo a un destino (para las pruebas).
    #[cfg(test)]
    pub fn sending_canvas(&self, id: u64) -> Option<Canvas> {
        let guard = self.inner.session.lock();
        let session = guard.as_ref()?;
        session.pipelines.iter().position(|p| {
            p.as_ref().is_some_and(|p| p.hub.broadcaster.read().as_ref().is_some_and(|b| b.statuses().iter().any(|s| s.id == id)))
        })
        .map(|i| if i == 0 { Canvas::Main } else { Canvas::Vertical })
    }

    pub fn remove_destination(&self, id: u64) {
        let mut session_guard = self.inner.session.lock();
        if let Some(session) = session_guard.as_mut() {
            for pipeline in session.pipelines.iter().flatten() {
                let mut b_guard = pipeline.hub.broadcaster.write();
                if let Some(b) = b_guard.as_mut() {
                    b.remove(id);
                    if b.is_empty() {
                        if let Some(old) = b_guard.take() {
                            old.stop();
                        }
                    }
                }
            }
            let any_live = session.pipelines.iter().flatten().any(|p| p.hub.broadcaster.read().is_some());
            if !any_live {
                *self.inner.stream_started.lock() = None;
            }
        }
        self.cleanup_session_if_idle(&mut session_guard);
    }

    pub fn resync_stream(&self) -> bool {
        let guard = self.inner.session.lock();
        let Some(session) = guard.as_ref() else { return false };
        let cutoff = session.started.elapsed().as_millis() as u32;
        let mut any = false;
        for pipeline in session.pipelines.iter().flatten() {
            if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
                any |= b.resync(cutoff);
            }
        }
        any
    }

    pub fn stop_stream(&self) {
        let mut session_guard = self.inner.session.lock();
        if let Some(session) = session_guard.as_mut() {
            for pipeline in session.pipelines.iter().flatten() {
                if let Some(b) = pipeline.hub.broadcaster.write().take() {
                    b.stop();
                }
            }
        }
        *self.inner.stream_started.lock() = None;
        self.cleanup_session_if_idle(&mut session_guard);
    }

    pub fn start_record(&self, config: &Config) -> Result<PathBuf> {
        let mut session_guard = self.inner.session.lock();
        let session = Self::ensure_session(&mut session_guard, &self.inner.mixer, config)?;
        let pipeline = Self::ensure_pipeline(session, Canvas::Main, config)?;
        let dir = if config.output.record_dir.trim().is_empty() {
            dirs::video_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(crate::brand::DATA_DIR)
                .to_string_lossy()
                .into_owned()
        } else {
            config.output.record_dir.clone()
        };
        let headers = pipeline.hub.headers.lock().clone();
        let req = pipeline.encoder.lock().requester();
        let info = StreamInfo {
            width: pipeline.info.width,
            height: pipeline.info.height,
            fps: pipeline.info.fps,
            video_kbps: pipeline.info.video_kbps,
            audio_kbps: pipeline.info.audio_kbps,
            hevc: pipeline.info.hevc,
        };
        let recorder = Recorder::start(&dir, info, headers, req, &self.inner.workers)?;
        let path = recorder.path.clone();
        *pipeline.hub.recorder.write() = Some(recorder);
        pipeline.hub.sync_headers();
        *self.inner.record_started.lock() = Some(Instant::now());
        *self.inner.last_record_error.lock() = None;
        Ok(path)
    }

    pub fn stop_record(&self) -> Option<PathBuf> {
        let mut session_guard = self.inner.session.lock();
        let mut path = None;
        if let Some(session) = session_guard.as_mut() {
            if let Some(pipeline) = &session.pipelines[ix(Canvas::Main)] {
                if let Some(rec) = pipeline.hub.recorder.write().take() {
                    path = Some(rec.path.clone());
                    *self.inner.last_record_error.lock() = rec.error.lock().clone();
                    drop(rec);
                }
            }
        }
        *self.inner.record_started.lock() = None;
        self.cleanup_session_if_idle(&mut session_guard);
        path
    }

    pub fn levels(&self) -> Levels {
        Levels {
            mic: self.inner.mixer.mic.take_peak(),
            system: self.inner.mixer.system.take_peak(),
            master: self.inner.mixer.take_master_peak(),
            mic_live: self.inner.mixer.mic.is_live(),
            system_live: self.inner.mixer.system.is_live(),
            mic_clipping: self.inner.mixer.mic.clipping(),
        }
    }

    pub fn stats(&self) -> Stats {
        let mut dests = Vec::new();
        let mut bitrates = Vec::new();
        let mut encoders = Vec::new();
        let mut total_kbps = 0u32;
        let mut record_bytes = 0u64;
        let mut record_error = self.inner.last_record_error.lock().clone();

        if let Some(session) = self.inner.session.lock().as_ref() {
            for (i, slot) in session.pipelines.iter().enumerate() {
                let Some(pipeline) = slot else { continue };
                let canvas = if i == 0 { Canvas::Main } else { Canvas::Vertical };
                bitrates.push(CanvasBitrate { canvas, current: pipeline.bitrate_kbps, target: pipeline.bitrate_kbps });
                encoders.push(EncoderStatus {
                    canvas,
                    kind: pipeline.encoder_kind,
                    hardware: Some(pipeline.hardware),
                    detail: Some(pipeline.encoder_name.clone()),
                });
                if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
                    for st in b.statuses() {
                        let kbps = st.kbps.load(Ordering::Relaxed);
                        total_kbps = total_kbps.saturating_add(kbps);
                        dests.push(DestStats {
                            id: st.id,
                            state: Some(st.state()),
                            kbps,
                            dropped_frames: st.dropped_frames.load(Ordering::Relaxed),
                            total_frames: st.total_frames.load(Ordering::Relaxed),
                        });
                    }
                }
                if let Some(rec) = pipeline.hub.recorder.read().as_ref() {
                    record_bytes = rec.bytes.load(Ordering::Relaxed);
                    if let Some(err) = rec.error.lock().clone() {
                        record_error = Some(err);
                    }
                }
            }
        }

        let stream_secs = self.inner.stream_started.lock().map_or(0, |t| t.elapsed().as_secs());
        let record_secs = self.inner.record_started.lock().map_or(0, |t| t.elapsed().as_secs());

        Stats {
            render_fps: f32::from_bits(self.inner.render_fps.load(Ordering::Relaxed)),
            streaming: self.is_streaming(),
            recording: self.is_recording(),
            stream_secs,
            record_secs,
            frames_encoded: self.inner.frames_encoded.load(Ordering::Relaxed),
            frames_lagged: self.inner.frames_lagged.load(Ordering::Relaxed),
            frames_failed: self.inner.frames_failed.load(Ordering::Relaxed),
            total_kbps,
            dests,
            bitrates,
            record_bytes,
            record_error,
            cpu_percent: 0.0,
            mem_mb: 0.0,
            gpu: GpuStats {
                renderer: Renderer::Metal { name: "Windows (WGC · Media Foundation H.264)".into(), registry_id: 0 },
                ..Default::default()
            },
            encoders,
            enhanced: None,
        }
    }

    pub fn wait_for_outputs(&self) {
        self.inner.workers.wait();
    }

    pub fn shutdown(&self) {
        self.inner.running.store(false, Ordering::Relaxed);
        self.stop_stream();
        let _ = self.stop_record();
        *self.inner.mic_capture.lock() = None;
        *self.inner.sys_capture.lock() = None;
        *self.inner.monitor.lock() = None;
        self.inner.captures.lock().clear();
        self.inner.mixer.shutdown();
    }
}

#[derive(Default)]
struct RenderState {
    buffers: [Vec<u8>; 2],
    from_buf: Vec<u8>,
    last_key: [u64; 2],
    last_size: [(u32, u32); 2],
    /// Modo estudio: la escena editada, compuesta al tamaño del preview.
    studio_buf: Vec<u8>,
    studio_key: u64,
    studio_size: (u32, u32),
    /// Entrada y salida de los cintillos en cada lienzo.
    poses: [Poses; 2],
}

/// Reduce un cuadro BGRA ya compuesto a `(dst_w, dst_h)` para el preview de GPUI
/// sin bloquear el hilo de interfaz con copias de 8 MB.
fn downsample_preview(src: &[u8], (src_w, src_h): (u32, u32), (dst_w, dst_h): (u32, u32)) -> PixelBuffer {
    let (dst_w, dst_h) = (dst_w.max(2) & !1, dst_h.max(2) & !1);
    if src_w <= dst_w && src_h <= dst_h {
        return PixelBuffer::new(src_w, src_h, src.to_vec());
    }
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    let step_x = ((u64::from(src_w) << 16) / u64::from(dst_w)) as usize;
    let step_y = ((u64::from(src_h) << 16) / u64::from(dst_h)) as usize;
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    for y in 0..dst_h as usize {
        let sy = (y * step_y) >> 16;
        let s_row = sy * src_stride;
        let d_row = y * dst_stride;
        let mut sx_fp = 0usize;
        for x in 0..dst_w as usize {
            let s_at = s_row + (sx_fp >> 16) * 4;
            let d_at = d_row + x * 4;
            out[d_at..d_at + 4].copy_from_slice(&src[s_at..s_at + 4]);
            sx_fp += step_x;
        }
    }
    PixelBuffer::new(dst_w, dst_h, out)
}

fn render_step(inner: &Inner, video: &VideoSettings, state: &mut RenderState, tick: u64) {
    let scene = inner.scene.lock().clone();
    let studio = inner.studio.lock().clone();
    let vertical = *inner.vertical.lock();
    let preview_canvases = inner.preview_canvases.lock().clone();
    let chat_messages = inner.chat_messages.lock().clone();
    let chat_highlight = inner.chat_highlight.lock().clone();
    let twitch_alert = inner.twitch_alert.lock().clone();

    // Instantánea de las capturas activas y tamaños nativos.
    let mut frames: HashMap<u64, CapturedFrame> = HashMap::new();
    let mut cap_hash = inner.scene_version.load(Ordering::Relaxed);
    {
        let caps = inner.captures.lock();
        let mut native = inner.native_sizes.lock();
        for (&id, active) in caps.iter() {
            if let Some(frame) = active.slot.lock().clone() {
                native.insert(id, (frame.source_size.0 as f32, frame.source_size.1 as f32));
                cap_hash = cap_hash.wrapping_mul(31).wrapping_add(frame.generation);
                frames.insert(id, frame);
            }
        }
    }
    // Una cuenta atrás se recompone justo cuando cambia el segundo que muestra.
    let now_ms = crate::config::now_ms();
    for source in scene.sources.iter().chain(studio.iter().flat_map(|s| s.sources.iter())) {
        if let SourceKind::Countdown(c) = &source.kind {
            cap_hash = cap_hash.wrapping_mul(31).wrapping_add(c.remaining_secs(now_ms));
        }
    }

    // Avanza la transición activa si existe.
    let transition = {
        let mut t_guard = inner.active_transition.lock();
        match t_guard.as_ref() {
            Some(t) if t.started.elapsed() >= t.duration => {
                *t_guard = None;
                None
            }
            Some(t) => Some((t.clone(), (t.started.elapsed().as_secs_f32() / t.duration.as_secs_f32()).clamp(0.0, 1.0))),
            None => None,
        }
    };

    // Comprueba qué pipelines de codificación están activos.
    let active_pipelines: [Option<(Arc<Pipeline>, u32)>; 2] = {
        let guard = inner.session.lock();
        match guard.as_ref() {
            Some(s) => {
                let ts_ms = s.started.elapsed().as_millis() as u32;
                [s.pipelines[0].clone().map(|p| (p, ts_ms)), s.pipelines[1].clone().map(|p| (p, ts_ms))]
            }
            None => [None, None],
        }
    };
    let any_live = active_pipelines[0].is_some() || active_pipelines[1].is_some();

    let mut preview_updated = false;
    let mut comp = inner.compositor.lock();

    for canvas in [Canvas::Main, Canvas::Vertical] {
        let ci = ix(canvas);
        let canvas_size = match canvas {
            Canvas::Main => (video.width, video.height),
            Canvas::Vertical => match vertical {
                Some(sz) => sz,
                None => continue,
            },
        };
        let want_preview = preview_canvases.contains(&canvas);
        let pipeline = &active_pipelines[ci];
        if !want_preview && pipeline.is_none() {
            continue;
        }
        // Si estamos emitiendo otro lienzo y éste sólo está en preview, lo actualizamos a la mitad de ritmo
        // para dedicar toda la CPU al lienzo en directo.
        if any_live && pipeline.is_none() && (tick % 2 != 0) {
            continue;
        }

        // Mientras un cintillo se mueve, cada cuadro es distinto.
        let key = if state.poses[ci].update(&scene, canvas, Instant::now()) {
            cap_hash.wrapping_mul(31).wrapping_add(super::sys::now_ns())
        } else {
            cap_hash
        };

        let preview_size = *inner.preview_sizes[ci].lock();
        let out_size = if let Some((pipe, _)) = pipeline {
            pipe.encoder.lock().dimensions()
        } else {
            preview_size
        };

        // Si la escena y las capturas no cambiaron desde el cuadro anterior,
        // reutilizamos el búfer ya compuesto sin gastar CPU (0 ms de composición).
        let dirty = transition.is_some()
            || state.last_key[ci] != key
            || state.last_size[ci] != out_size
            || state.buffers[ci].len() != out_size.0 as usize * out_size.1 as usize * 4;

        if dirty {
            let chat_rect = comp.compose_into(
                &mut state.buffers[ci],
                &scene,
                canvas,
                canvas_size,
                out_size,
                &frames,
                &chat_messages,
                chat_highlight.as_deref(),
                twitch_alert.as_deref(),
                Some(&state.poses[ci]),
            );
            if let Some((ref t, progress)) = transition {
                let _ = comp.compose_into(
                    &mut state.from_buf,
                    &t.from_scene,
                    canvas,
                    canvas_size,
                    out_size,
                    &frames,
                    &chat_messages,
                    chat_highlight.as_deref(),
                    twitch_alert.as_deref(),
                    None,
                );
                state.buffers[ci] = WinCompositor::blend_transition(t.kind, &state.from_buf, &state.buffers[ci], progress);
            }
            *inner.chat_rects[ci].lock() = chat_rect;
            state.last_key[ci] = if transition.is_some() { 0 } else { key };
            state.last_size[ci] = out_size;
        }

        if let Some((pipe, ts_ms)) = pipeline {
            let mut enc = pipe.encoder.lock();
            match enc.encode(&state.buffers[ci], out_size.0, out_size.1, *ts_ms) {
                Ok(packets) => {
                    for pkt in packets {
                        pipe.hub.push(&pkt);
                    }
                    inner.frames_encoded.fetch_add(1, Ordering::Relaxed);
                }
                Err(err) => {
                    inner.frames_failed.fetch_add(1, Ordering::Relaxed);
                    log::warn!("Error codificando frame ({canvas:?}): {err:#}");
                }
            }
        }

        // Sólo actualizamos el preview si el cuadro cambió (evita subir texturas idénticas a la UI).
        // En modo estudio, el horizontal en directo va al panel «Programa».
        let target = if canvas == Canvas::Main && studio.is_some() { &inner.program_frame } else { &inner.preview_frames[ci] };
        if want_preview && (dirty || target.lock().is_none()) {
            let pb = downsample_preview(&state.buffers[ci], out_size, preview_size);
            *target.lock() = Some(pb);
            preview_updated = true;
        }
    }
    // Modo estudio: la escena que se edita, sólo para la vista previa.
    if let Some(studio) = studio.as_ref().filter(|_| preview_canvases.contains(&Canvas::Main)) {
        let size = *inner.preview_sizes[0].lock();
        let mut key = cap_hash.wrapping_mul(31).wrapping_add(studio.id);
        let scrolling = |s: &Source| s.layout(Canvas::Main).visible && matches!(&s.kind, SourceKind::LowerThird(l) if scrolls(l));
        if studio.sources.iter().any(scrolling) {
            key = key.wrapping_mul(31).wrapping_add(super::sys::now_ns());
        }
        if state.studio_key != key || state.studio_size != size || inner.preview_frames[0].lock().is_none() {
            let _ = comp.compose_into(
                &mut state.studio_buf,
                studio,
                Canvas::Main,
                (video.width, video.height),
                size,
                &frames,
                &chat_messages,
                chat_highlight.as_deref(),
                twitch_alert.as_deref(),
                None,
            );
            state.studio_key = key;
            state.studio_size = size;
            *inner.preview_frames[0].lock() = Some(PixelBuffer::new(size.0, size.1, state.studio_buf.clone()));
            preview_updated = true;
        }
    }
    drop(comp);

    if preview_updated {
        let _ = inner.preview_tx.try_send(());
    }
}

#[cfg(test)]
pub(crate) fn fake_server() -> (u16, std::sync::mpsc::Receiver<super::rtmp::Message>) {
    use super::flv::{Amf, amf_decode_all};
    use super::rtmp::{ChunkReader, write_chunks};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut sock, _)) = listener.accept() else { return };
        let _ = sock.set_read_timeout(Some(Duration::from_secs(10)));
        let mut c0c1 = [0u8; 1537];
        if sock.read_exact(&mut c0c1).is_err() {
            return;
        }
        let mut s = vec![3u8];
        s.extend_from_slice(&[0u8; 1536]);
        s.extend_from_slice(&c0c1[1..]);
        let _ = sock.write_all(&s);
        let mut c2 = [0u8; 1536];
        if sock.read_exact(&mut c2).is_err() {
            return;
        }
        let send_cmd = |sock: &mut std::net::TcpStream, vals: &[Amf]| {
            let mut body = Vec::new();
            for v in vals {
                v.encode(&mut body);
            }
            let mut out = Vec::new();
            write_chunks(&mut out, 3, 20, 0, 0, &body, 128);
            let _ = sock.write_all(&out);
        };
        let mut reader = ChunkReader::default();
        let mut buf = [0u8; 4096];
        while let Ok(n) = sock.read(&mut buf) {
            if n == 0 {
                break;
            }
            let Ok(msgs) = reader.feed(&buf[..n]) else { break };
            for msg in msgs {
                if msg.type_id == 20 {
                    let vals = amf_decode_all(&msg.payload);
                    match vals.first().and_then(Amf::as_str) {
                        Some("connect") => send_cmd(&mut sock, &[Amf::str("_result"), Amf::Number(1.0), Amf::Null, Amf::Object(vec![])]),
                        Some("createStream") => send_cmd(&mut sock, &[Amf::str("_result"), Amf::Number(4.0), Amf::Null, Amf::Number(1.0)]),
                        Some("publish") => send_cmd(
                            &mut sock,
                            &[
                                Amf::str("onStatus"),
                                Amf::Number(0.0),
                                Amf::Null,
                                Amf::Object(vec![("code".into(), Amf::str("NetStream.Publish.Start"))]),
                            ],
                        ),
                        _ => {}
                    }
                } else {
                    let _ = tx.send(msg);
                }
            }
        }
    });
    (port, rx)
}
