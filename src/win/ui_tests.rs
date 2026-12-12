// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Cada botón de la ventana, pulsado con el ratón simulado de GPUI: los clics
//! pasan por el hit-testing y el despacho reales. Captura la pantalla de verdad
//! y emite contra un servidor RTMP local; no abre micrófono ni sonido.

use super::capture::Canvas;
use super::overlay::Corner;
use super::{Destination, Studio, settings, theme};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, WindowBounds, WindowOptions, point, px, size,
};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

struct Ui {
    cx: VisualTestContext,
    handle: AnyWindowHandle,
    studio: Entity<Studio>,
}

impl Ui {
    fn open(cx: &mut TestAppContext) -> Self {
        // Ajustes por defecto: el archivo de las pruebas se borra antes.
        if let Some(path) = settings::path() {
            let _ = std::fs::remove_file(path);
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply(cx);
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1320.), px(820.)),
            })),
            ..WindowOptions::default()
        };
        let window = cx
            .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Studio::new(window, cx))))
            .expect("abrir la ventana");
        let handle: AnyWindowHandle = window.into();
        let studio = window.root(cx).expect("vista principal");
        let mut ui = Self { cx: VisualTestContext::from_window(handle, cx), handle, studio };
        ui.draw();
        ui
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            })
            .unwrap();
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<gpui_kit::Pixels> {
        self.draw();
        self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("no se ve «{selector}»"))
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.bounds(selector);
        self.cx.simulate_click(bounds.center(), Modifiers::default());
        self.draw();
    }

    /// Clic a una fracción `x` del ancho (para el deslizador).
    fn click_at(&mut self, selector: &'static str, x: f32) {
        let bounds = self.bounds(selector);
        let position = point(bounds.origin.x + bounds.size.width * x, bounds.center().y);
        self.cx.simulate_click(position, Modifiers::default());
        self.draw();
    }

    fn type_into(&mut self, selector: &'static str, text: &str) {
        self.click(selector);
        self.cx.simulate_input(text);
        self.draw();
    }

    /// Desplaza la lista hasta que `selector` quede dentro de `list`.
    fn scroll_into_view(&mut self, list: &'static str, selector: &'static str) {
        for _ in 0..10 {
            let (area, item) = (self.bounds(list), self.bounds(selector));
            if item.bottom() <= area.bottom() {
                return;
            }
            self.cx.simulate_event(ScrollWheelEvent {
                position: area.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
                ..Default::default()
            });
            self.draw();
        }
        panic!("«{selector}» no llega a verse en «{list}»");
    }

    fn read<T>(&mut self, f: impl FnOnce(&Studio) -> T) -> T {
        self.studio.read_with(&self.cx, |studio, _| f(studio))
    }

    /// Espera a algo que llega de otro hilo (captura, emisión).
    fn wait(&mut self, what: &str, done: impl Fn(&Studio) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !self.read(&done) {
            assert!(Instant::now() < deadline, "no llegó: {what}");
            std::thread::sleep(Duration::from_millis(30));
            self.draw();
        }
    }
}

#[gpui_kit::test]
fn every_button_does_its_job(cx: &mut TestAppContext) {
    let mut ui = Ui::open(cx);

    // Barra superior: mostrar y ocultar el lienzo vertical.
    assert!(ui.read(|s| s.show_vertical));
    ui.click("show-vertical");
    assert!(!ui.read(|s| s.show_vertical));
    assert!(ui.cx.debug_bounds("out-vertical").is_none(), "sin vertical no se elige lienzo");
    ui.click("show-vertical");
    assert!(ui.read(|s| s.show_vertical));

    // Lienzo vacío: capturar desde el aviso.
    ui.click("stage-capture");
    ui.wait("imagen de la pantalla en los dos lienzos", |s| s.images.iter().all(Option::is_some));

    // Recortada / entera.
    let crop = ui.read(|s| s.crop_vertical);
    ui.click("crop");
    assert_eq!(ui.read(|s| s.crop_vertical), !crop);
    ui.click("crop");
    assert_eq!(ui.read(|s| s.crop_vertical), crop);

    // Fuentes: quitar la pantalla y volver a capturarla desde su fila.
    ui.click("stop");
    assert!(ui.read(|s| s.capture.is_none() && s.images.iter().all(Option::is_none)));
    ui.click("monitor-0");
    ui.wait("imagen tras capturar desde Fuentes", |s| s.images[0].is_some());

    // Logo: elegir (diálogo simulado), mover de esquina y quitar.
    let png = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(png.path()).unwrap();
    ui.click("logo");
    assert!(ui.cx.did_prompt_for_paths(), "«Elegir…» abre el selector de archivos");
    let chosen = png.path().to_path_buf();
    ui.cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
    ui.wait("logo cargado", |s| s.logo.is_some());
    let corner = ui.read(|s| s.corner);
    ui.click("corner");
    assert_eq!(ui.read(|s| s.corner), corner.next());
    ui.click("remove-logo");
    assert!(ui.read(|s| s.logo.is_none() && s.logo_path.is_none()));

    // Mezclador: silenciar, reactivar y bajar el volumen.
    for (mute, volume, microphone) in [("mute-0", "volume-0", true), ("mute-1", "volume-1", false)] {
        let enabled = |s: &Studio| {
            let channel = if microphone { &s.audio.microphone } else { &s.audio.system };
            channel.enabled.load(Ordering::Relaxed)
        };
        ui.click(mute);
        assert!(!ui.read(enabled), "{mute} silencia");
        ui.click(mute);
        assert!(ui.read(enabled), "{mute} reactiva");
        ui.click_at(volume, 0.1);
        let level = ui.read(|s| if microphone { s.audio.microphone.volume.get() } else { s.audio.system.volume.get() });
        assert!(level < 0.3, "{volume}: clic a la izquierda baja el volumen ({level})");
    }

    // Destinos: cada interruptor elige el suyo.
    for (selector, destination) in [
        ("destination-YouTube", Destination::YouTube),
        ("destination-Twitch", Destination::Twitch),
        ("destination-Facebook", Destination::Facebook),
        ("destination-Kick", Destination::Kick),
        ("destination-X", Destination::X),
        ("destination-RTMP propio", Destination::Custom),
    ] {
        ui.scroll_into_view("destinations", selector);
        ui.click(selector);
        assert_eq!(ui.read(|s| s.destination), destination, "{selector}");
    }

    // Controles: lienzo de salida.
    ui.click("out-vertical");
    assert_eq!(ui.read(|s| s.output), Canvas::Vertical);
    ui.click("out-horizontal");
    assert_eq!(ui.read(|s| s.output), Canvas::Horizontal);

    // Transmitir a un servidor RTMP local con la clave escrita en Destinos.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("rtmp://127.0.0.1:{}/app", listener.local_addr().unwrap().port());
    let server = std::thread::spawn(move || super::stream::tests::fake_server(listener.accept().unwrap().0, usize::MAX));
    ui.type_into("server", &url);
    ui.type_into("key", "clave");
    ui.click("go-live");
    ui.wait("EN VIVO", |s| s.live.since.is_some());
    assert!(ui.cx.debug_bounds("out-vertical").is_some());
    ui.click("out-vertical");
    assert_eq!(ui.read(|s| s.output), Canvas::Horizontal, "el lienzo no cambia en pleno directo");
    std::thread::sleep(Duration::from_millis(400));
    ui.click("end-live");
    assert!(ui.read(|s| s.live.stream.is_none()));
    let media = server.join().unwrap();
    assert!(media.iter().any(|(kind, _)| *kind == 9), "llegó vídeo al servidor");

    // Grabar y detener.
    ui.click("record");
    ui.wait("grabando", |s| s.recording.since.is_some());
    std::thread::sleep(Duration::from_millis(600));
    ui.click("end-record");
    let message = ui.read(|s| s.recording.message.clone());
    let path = message.strip_prefix("Grabación guardada en ").unwrap_or_else(|| panic!("mensaje: {message}"));
    let file = std::fs::read(path).unwrap();
    assert!(file.windows(4).any(|window| window == b"moov"), "el MP4 quedó cerrado");
    let _ = std::fs::remove_file(path);

    // Lo elegido se guarda (sin la clave).
    let saved = std::fs::read_to_string(settings::path().unwrap()).unwrap();
    assert!(saved.contains("RTMP propio") && saved.contains(&url) && !saved.contains("clave"), "{saved}");
    let corner_saved: Corner = ui.read(|s| s.corner);
    assert_eq!(settings::Settings::load(&settings::path().unwrap()).corner, corner_saved);
}
