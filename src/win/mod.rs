// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Aplicación de Windows: captura un monitor, lo emite por RTMP y lo graba.
//! La interfaz (`view`) sigue el diseño de la de macOS con lo ya portado.

mod audio;
mod capture;
mod overlay;
mod settings;
mod stream;
mod theme;
mod view;
#[cfg(test)]
mod ui_tests;

use audio::Mix;
use capture::{Canvas, Capture, Latest, Overlay, PerCanvas, Preview};
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::InputState;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use overlay::{Corner, Logo};
use settings::Settings;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use stream::{Audio, Event, Stream, Target};
use windows_capture::monitor::Monitor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    YouTube,
    Twitch,
    Kick,
    X,
    Facebook,
    Custom,
}

impl Destination {
    const ALL: [Destination; 6] = [Self::YouTube, Self::Twitch, Self::Facebook, Self::Kick, Self::X, Self::Custom];

    fn name(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::Twitch => "Twitch",
            Self::Kick => "Kick",
            Self::X => "X",
            Self::Facebook => "Facebook",
            Self::Custom => "RTMP propio",
        }
    }

    fn logo(self) -> Option<&'static str> {
        match self {
            Self::YouTube => Some("midulive/platforms/youtube.svg"),
            Self::Twitch => Some("midulive/platforms/twitch.svg"),
            Self::Kick => Some("midulive/platforms/kick.svg"),
            Self::X => Some("midulive/platforms/x.svg"),
            // Sin logo propio entre los recursos: usa el icono genérico.
            Self::Facebook | Self::Custom => None,
        }
    }

    /// Servidor de ingesta; el propio lo escribe el usuario.
    fn server(self) -> Option<&'static str> {
        match self {
            Self::YouTube => Some("rtmps://a.rtmps.youtube.com:443/live2"),
            Self::Twitch => Some("rtmps://live.twitch.tv:443/app"),
            Self::Kick => Some("rtmps://fa723fc1b171.global-contribute.live-video.net:443/app"),
            Self::X => Some("rtmps://va.pscp.tv:443/x"),
            Self::Facebook => Some("rtmps://live-api-s.facebook.com:443/rtmp"),
            Self::Custom => None,
        }
    }
}

/// Estado de la emisión o de la grabación.
#[derive(Default)]
struct Session {
    stream: Option<Stream>,
    updates: Option<Task<()>>,
    /// Desde cuándo está en marcha.
    since: Option<Instant>,
    message: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Live,
    Record,
}

struct Studio {
    destination: Destination,
    /// Claves de emisión, una por destino: sólo en memoria.
    keys: [Entity<InputState>; 6],
    server: Entity<InputState>,
    volumes: [Entity<SliderState>; 2],
    live: Session,
    recording: Session,
    /// Repinta vúmetros y reloj mientras hay una sesión.
    ticker: Option<Task<()>>,
    audio: Arc<Mix>,
    logo: Option<Arc<Logo>>,
    logo_path: Option<PathBuf>,
    corner: Corner,
    latest: Option<PerCanvas<Latest>>,
    /// Lienzo que se emite o graba al iniciar la próxima sesión.
    output: Canvas,
    show_vertical: bool,
    crop_vertical: bool,
    capture: Option<Capture>,
    /// Tarea que lleva los cuadros a la ventana; soltarla la cancela.
    updates: Option<Task<()>>,
    images: PerCanvas<Option<Arc<RenderImage>>>,
    source: Option<(u32, u32)>,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Studio {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = settings::path().map(|path| Settings::load(&path)).unwrap_or_default();
        let mix = Mix::default();
        mix.microphone.enabled.store(saved.microphone, Ordering::Relaxed);
        mix.system.enabled.store(saved.system_audio, Ordering::Relaxed);
        mix.microphone.volume.set(saved.microphone_volume);
        mix.system.volume.set(saved.system_volume);
        // Si el archivo del logo ya no está, se sigue sin él.
        let logo = saved.logo.as_deref().and_then(|path| Logo::load(path).ok()).map(Arc::new);
        let keys = std::array::from_fn(|_| {
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Clave de transmisión"))
        });
        let server =
            cx.new(|cx| InputState::new(window, cx).default_value(saved.server).placeholder("rtmps://servidor/app"));
        let volumes: [Entity<SliderState>; 2] = [saved.microphone_volume, saved.system_volume]
            .map(|volume| cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(volume)));
        let mut subscriptions: Vec<Subscription> = volumes
            .iter()
            .enumerate()
            .map(|(index, slider)| {
                cx.subscribe(slider, move |this: &mut Self, _, event: &SliderEvent, cx| {
                    if let SliderEvent::Change(value) = event {
                        let channel = if index == 0 { &this.audio.microphone } else { &this.audio.system };
                        channel.volume.set(value.start());
                        cx.notify();
                    }
                })
            })
            .collect();
        // Al cerrar la ventana grabando, el MP4 se termina de escribir.
        subscriptions.push(cx.on_app_quit(|this, cx| {
            this.save_settings(cx);
            this.recording.stream = None;
            async {}
        }));
        Self {
            destination: Destination::ALL
                .into_iter()
                .find(|destination| destination.name() == saved.destination)
                .unwrap_or(Destination::Twitch),
            keys,
            server,
            volumes,
            live: Session::default(),
            recording: Session::default(),
            ticker: None,
            audio: Arc::new(mix),
            logo,
            logo_path: saved.logo,
            corner: saved.corner,
            latest: None,
            output: Canvas::Horizontal,
            show_vertical: saved.show_vertical,
            crop_vertical: saved.crop_vertical,
            capture: None,
            updates: None,
            images: Default::default(),
            source: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn save_settings(&self, cx: &App) {
        let Some(path) = settings::path() else { return };
        let settings = Settings {
            destination: self.destination.name().into(),
            server: self.server.read(cx).value().to_string(),
            logo: self.logo_path.clone(),
            corner: self.corner,
            microphone: self.audio.microphone.enabled.load(Ordering::Relaxed),
            system_audio: self.audio.system.enabled.load(Ordering::Relaxed),
            microphone_volume: self.audio.microphone.volume.get(),
            system_volume: self.audio.system.volume.get(),
            show_vertical: self.show_vertical,
            crop_vertical: self.crop_vertical,
        };
        if let Err(error) = settings.save(&path) {
            eprintln!("No se pudieron guardar los ajustes: {error}");
        }
    }

    fn session(&mut self, kind: Kind) -> &mut Session {
        match kind {
            Kind::Live => &mut self.live,
            Kind::Record => &mut self.recording,
        }
    }

    fn has_key(&self, destination: Destination, cx: &App) -> bool {
        !self.keys[destination as usize].read(cx).value().trim().is_empty()
    }

    fn go_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self
            .destination
            .server()
            .map_or_else(|| self.server.read(cx).value().to_string(), str::to_string);
        let key = self.keys[self.destination as usize].read(cx).value().to_string();
        self.save_settings(cx);
        self.begin(Kind::Live, Target::Rtmp { server, key }, window, cx);
    }

    fn record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Las pruebas graban en una carpeta temporal.
        let videos = if cfg!(test) { Some(std::env::temp_dir().join("midulive-test-videos")) } else { dirs::video_dir() };
        let Some(videos) = videos else {
            self.recording.message = "No se encontró la carpeta de vídeos.".into();
            cx.notify();
            return;
        };
        self.begin(Kind::Record, Target::File(videos.join("Midulive")), window, cx);
    }

    fn begin(&mut self, kind: Kind, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(latest) = self.latest.as_ref().map(|latest| latest[self.output as usize].clone()) else {
            self.session(kind).message = "Primero captura la pantalla.".into();
            cx.notify();
            return;
        };
        // En las pruebas no se abren el micrófono ni el sonido del sistema.
        let audio = Audio { mix: self.audio.clone(), devices: cfg!(not(test)) };
        let (stream, events) = Stream::start(target, latest, audio);
        let updates = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.handle(kind, event, cx)).is_err() {
                    break;
                }
            }
        });
        let session = self.session(kind);
        session.stream = Some(stream);
        session.updates = Some(updates);
        session.since = None;
        session.message = if kind == Kind::Live { "Conectando…" } else { "Preparando la grabación…" }.into();
        self.tick(window, cx);
        cx.notify();
    }

    fn handle(&mut self, kind: Kind, event: Event, cx: &mut Context<Self>) {
        let session = self.session(kind);
        match event {
            Event::Live(warnings, path) => {
                session.since.get_or_insert_with(Instant::now);
                let file = path.map(|path| format!("Grabando en {}", path.display()));
                session.message = file.into_iter().chain(warnings).collect::<Vec<_>>().join(" · ");
            }
            Event::Reconnecting(error) => session.message = format!("Reconectando… ({error})"),
            Event::Failed(error) => {
                session.stream = None;
                session.since = None;
                let what = if kind == Kind::Live { "transmitir" } else { "grabar" };
                session.message = format!("No se pudo {what}: {error}");
            }
        }
        cx.notify();
    }

    fn end(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let session = self.session(kind);
        let was_recording = kind == Kind::Record && session.since.is_some();
        session.updates = None;
        session.stream = None;
        session.since = None;
        session.message = if was_recording {
            session.message.replacen("Grabando en", "Grabación guardada en", 1)
        } else {
            String::new()
        };
        cx.notify();
    }

    /// Unas 12 veces por segundo mientras haya algo en marcha.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(80)).await;
                let running = this.update(cx, |this, cx| {
                    cx.notify();
                    let running = this.live.stream.is_some() || this.recording.stream.is_some();
                    if !running {
                        this.audio.silence();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn overlay(&self) -> Overlay {
        self.logo.clone().map(|logo| (logo, self.corner))
    }

    fn apply_overlay(&mut self, cx: &mut Context<Self>) {
        if let Some(capture) = &self.capture {
            capture.set_overlay(self.overlay());
        }
        self.save_settings(cx);
        cx.notify();
    }

    fn choose_logo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Elegir logo".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            // Decodificar una imagen grande no debe congelar la ventana.
            let source = path.clone();
            let logo = cx.background_spawn(async move { Logo::load(&source) }).await;
            let applied = this.update(cx, |this, cx| {
                match logo {
                    Ok(logo) => {
                        this.logo = Some(Arc::new(logo));
                        this.logo_path = Some(path);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(format!("No se pudo abrir la imagen: {error}")),
                }
                this.apply_overlay(cx);
            });
            if applied.is_err() {
                eprintln!("La ventana se cerró al elegir el logo");
            }
        })
        .detach();
    }

    fn start_capture(&mut self, monitor: Monitor, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_capture(window, cx);
        match Capture::start(monitor, self.overlay(), self.crop_vertical) {
            Ok((capture, frames, latest)) => {
                self.capture = Some(capture);
                self.latest = Some(latest);
                self.updates = Some(cx.spawn_in(window, async move |this, cx| {
                    while let Ok(previews) = frames.recv().await {
                        let shown = this.update_in(cx, |this, window, cx| this.show(previews, window, cx));
                        if shown.is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.error = Some(format!("No se pudo capturar: {error}")),
        }
        cx.notify();
    }

    /// Sin pantalla no hay nada que emitir: se detienen también las sesiones.
    fn stop_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end(Kind::Live, cx);
        self.end(Kind::Record, cx);
        self.latest = None;
        self.updates = None;
        self.capture = None;
        self.source = None;
        self.error = None;
        self.replace_images(Default::default(), window);
        cx.notify();
    }

    fn show(&mut self, previews: PerCanvas<Arc<Preview>>, window: &mut Window, cx: &mut Context<Self>) {
        self.source = Some(previews[0].source);
        let images = previews.map(|preview| {
            // GPUI espera BGRA aunque el tipo de `image` se llame RGBA.
            let buffer = image::RgbaImage::from_raw(preview.width, preview.height, preview.pixels.clone());
            buffer.map(|buffer| Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
        });
        self.replace_images(images, window);
        cx.notify();
    }

    /// Libera las texturas anteriores: sin esto cada cuadro se queda en memoria.
    fn replace_images(&mut self, images: PerCanvas<Option<Arc<RenderImage>>>, window: &mut Window) {
        for old in std::mem::replace(&mut self.images, images).into_iter().flatten() {
            if let Err(error) = window.drop_image(old) {
                eprintln!("No se pudo liberar el cuadro anterior: {error:#}");
            }
        }
    }

    fn toggle_vertical(&mut self, cx: &mut Context<Self>) {
        self.show_vertical = !self.show_vertical;
        if !self.show_vertical {
            self.output = Canvas::Horizontal;
        }
        self.save_settings(cx);
        cx.notify();
    }

    fn toggle_crop(&mut self, cx: &mut Context<Self>) {
        self.crop_vertical = !self.crop_vertical;
        if let Some(capture) = &self.capture {
            capture.set_crop_vertical(self.crop_vertical);
        }
        self.save_settings(cx);
        cx.notify();
    }
}
pub fn run() {
    gpui_kit::application().with_assets(theme::Assets).with_quit_mode(QuitMode::LastWindowClosed).run(
        |cx: &mut App| {
            gpui_kit::init(cx);
            theme::apply(cx);
            let bounds = Bounds::centered(None, size(px(1320.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1040.), px(640.))),
                ..TitleBar::window_options()
            };
            if let Err(error) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Studio::new(window, cx))) {
                eprintln!("No se pudo abrir la ventana: {error:#}");
                cx.quit();
                return;
            }
            cx.activate(true);
        },
    );
}
