// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Distribución de la ventana: lienzo, escenas, fuentes, mezclador, destinos,
//! controles y barra de estado.

use super::audio::Channel;
use super::capture::Canvas;
use super::{Destination, Kind, Session, Studio, theme};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::atomic::Ordering;
use windows_capture::monitor::Monitor;

const DOCK_HEIGHT: f32 = 268.;
const STATUS_HEIGHT: f32 = 28.;

fn icon(name: &str) -> Icon {
    Icon::default().path(SharedString::from(format!("midulive/icons/{name}.svg")))
}

/// Columna del panel inferior con su título.
fn panel(title: &'static str, body: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .h_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(10.))
        .bg(theme::panel())
        .child(
            div()
                .flex_none()
                .px_3()
                .py_2()
                .text_xs()
                .font_semibold()
                .text_color(cx.theme().muted_foreground)
                .child(title.to_uppercase()),
        )
        .child(div().flex_1().min_h_0().child(body))
}

fn row() -> Div {
    h_flex().mx_1p5().px_2().h(px(30.)).gap_2().rounded(px(6.))
}

fn clock(seconds: u64) -> String {
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// Fracción de la barra para un pico lineal, en una escala de -60 a 0 dB.
fn meter_fraction(peak: f32) -> f32 {
    if peak <= 0.001 { 0.0 } else { (20.0 * peak.log10() / 60.0 + 1.0).clamp(0.0, 1.0) }
}

/// Barras izquierda y derecha.
fn meter(peaks: [f32; 2], cx: &App) -> Div {
    let track = cx.theme().muted;
    v_flex().gap(px(3.)).children(peaks.map(|peak| {
        let color = if peak > 0.7 { theme::warn() } else { theme::ok() };
        div()
            .h(px(4.))
            .w_full()
            .rounded_full()
            .bg(track)
            .child(div().h_full().rounded_full().bg(color).w(relative(meter_fraction(peak))))
    }))
}

impl Studio {
    fn top_bar(&self, cx: &mut Context<Self>) -> TitleBar {
        let vertical = Button::new("show-vertical").debug_selector(|| "show-vertical".into())
            .xsmall()
            .label("Vertical")
            .map(|button| if self.show_vertical { button.primary() } else { button.outline() })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_vertical(cx)));
        TitleBar::new()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_semibold().child("Midulive"))
                    .child(div().text_color(cx.theme().muted_foreground).child("/  Pantalla")),
            )
            // Sin esto, pulsar el botón arrastraría la ventana.
            .child(div().pr_2().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(vertical))
    }

    /// Imagen de un lienzo; sin captura, el aviso.
    fn canvas(&self, canvas: Canvas, empty: AnyElement) -> Div {
        let content = match &self.images[canvas as usize] {
            Some(image) => img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            None => empty,
        };
        div().flex_1().min_h_0().child(content)
    }

    fn canvas_label(&self, title: &'static str, canvas: Canvas) -> Div {
        // El punto marca el lienzo que se emite o graba.
        let dot = if self.output == canvas { theme::accent() } else { transparent_black() };
        h_flex()
            .flex_none()
            .h(px(22.))
            .gap_2()
            .child(div().size(px(6.)).rounded_full().bg(dot))
            .child(div().text_xs().font_semibold().child(title))
    }

    fn stage(&self, monitors: &[Monitor], window: &Window, cx: &mut Context<Self>) -> Div {
        let capture_hint = v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(cx.theme().muted_foreground)
            .child("Sin imagen")
            .children(monitors.first().copied().map(|monitor| {
                Button::new("stage-capture").debug_selector(|| "stage-capture".into())
                    .primary()
                    .label("Capturar pantalla")
                    .on_click(cx.listener(move |this, _, window, cx| this.start_capture(monitor, window, cx)))
            }))
            .into_any_element();
        let horizontal = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_1()
            .child(self.canvas_label("Horizontal", Canvas::Horizontal))
            .child(self.canvas(Canvas::Horizontal, capture_hint));
        // El vertical ocupa lo que pide su altura en 9:16.
        let height = f32::from(window.viewport_size().height) - 34. - DOCK_HEIGHT - STATUS_HEIGHT - 36. - 26.;
        let vertical = self.show_vertical.then(|| {
            let hint = v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .border_1()
                .border_color(cx.theme().border)
                .child("9:16")
                .into_any_element();
            let crop = Button::new("crop").debug_selector(|| "crop".into())
                .ghost()
                .xsmall()
                .label(if self.crop_vertical { "Recortada" } else { "Entera" })
                .tooltip("Cambiar entre recortar la pantalla o mostrarla entera")
                .on_click(cx.listener(|this, _, _, cx| this.toggle_crop(cx)));
            v_flex()
                .flex_none()
                .w(px((height * 9. / 16.).max(150.)))
                .h_full()
                .gap_1()
                .child(h_flex().justify_between().child(self.canvas_label("Vertical", Canvas::Vertical)).child(crop))
                .child(self.canvas(Canvas::Vertical, hint))
        });
        v_flex()
            .flex_1()
            .min_h_0()
            .p(px(18.))
            .gap_1()
            .bg(theme::stage())
            .child(h_flex().flex_1().min_h_0().gap_4().items_stretch().child(horizontal).children(vertical))
            .children(self.error.clone().map(|error| div().text_xs().text_color(theme::live()).child(error)))
    }
    fn scenes_panel(&self, cx: &App) -> Div {
        let list = v_flex().child(
            row()
                .bg(theme::row_selected())
                .child(div().size(px(6.)).rounded_full().bg(theme::accent()))
                .child("Pantalla"),
        );
        panel("Escenas", list, cx)
    }

    fn sources_panel(&self, monitors: &[Monitor], cx: &mut Context<Self>) -> Div {
        let screen = row()
            .child(icon("monitor"))
            .child(div().flex_1().child("Pantalla"))
            .children(monitors.iter().copied().enumerate().map(|(index, monitor)| {
                let number = if monitors.len() > 1 { format!(" {}", index + 1) } else { String::new() };
                Button::new(("monitor", index)).debug_selector(move || format!("monitor-{index}"))
                    .ghost()
                    .xsmall()
                    .label(format!("Capturar{number}"))
                    .on_click(cx.listener(move |this, _, window, cx| this.start_capture(monitor, window, cx)))
            }))
            .children(self.capture.is_some().then(|| {
                Button::new("stop").debug_selector(|| "stop".into())
                    .ghost()
                    .xsmall()
                    .label("Quitar")
                    .on_click(cx.listener(|this, _, window, cx| this.stop_capture(window, cx)))
            }));
        let mut logo = row().child(icon("image")).child(div().flex_1().child("Logo")).child(
            Button::new("logo").debug_selector(|| "logo".into())
                .ghost()
                .xsmall()
                .label(if self.logo.is_some() { "Cambiar" } else { "Elegir…" })
                .on_click(cx.listener(|this, _, window, cx| this.choose_logo(window, cx))),
        );
        if self.logo.is_some() {
            logo = logo
                .child(Button::new("corner").debug_selector(|| "corner".into()).ghost().xsmall().label("Mover").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.corner = this.corner.next();
                        this.apply_overlay(cx);
                    },
                )))
                .child(Button::new("remove-logo").debug_selector(|| "remove-logo".into()).ghost().xsmall().label("Quitar").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.logo = None;
                        this.logo_path = None;
                        this.apply_overlay(cx);
                    },
                )));
        }
        panel("Fuentes", v_flex().child(logo).child(screen), cx)
    }

    fn channel_strip(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let (name, channel): (_, &Channel) = if index == 0 {
            ("Micrófono", &self.audio.microphone)
        } else {
            ("Audio del sistema", &self.audio.system)
        };
        let enabled = channel.enabled.load(Ordering::Relaxed);
        let volume = channel.volume.get();
        let db = if volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20.0 * volume.log10()) };
        let peaks = [channel.peak[0].get(), channel.peak[1].get()];
        let mute = Button::new(("mute", index)).debug_selector(move || format!("mute-{index}"))
            .ghost()
            .xsmall()
            .icon(icon(match (enabled, index) {
                (true, _) => "volume",
                (false, 0) => "mic-off",
                (false, _) => "volume-off",
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                let channel = if index == 0 { &this.audio.microphone } else { &this.audio.system };
                channel.enabled.fetch_xor(true, Ordering::Relaxed);
                this.save_settings(cx);
                cx.notify();
            }));
        let title = if enabled { name.to_string() } else { format!("{name} (silenciado)") };
        v_flex()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().child(title))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(db)),
            )
            .child(meter(peaks, cx))
            .child(h_flex().gap_2().child(mute).child(div().flex_1().debug_selector(move || format!("volume-{index}")).child(Slider::new(&self.volumes[index]))))
    }

    fn mixer_panel(&self, cx: &mut Context<Self>) -> Div {
        let running = self.live.stream.is_some() || self.recording.stream.is_some();
        let master = [self.audio.master[0].get(), self.audio.master[1].get()];
        let caption = if running { "Salida (máster)" } else { "Los niveles se ven al emitir o grabar" };
        let body = v_flex()
            .id("mixer")
            .size_full()
            .overflow_y_scroll()
            .child(self.channel_strip(0, cx))
            .child(self.channel_strip(1, cx))
            .child(
                v_flex()
                    .px_3()
                    .py_1p5()
                    .gap_1p5()
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(caption))
                    .child(meter(master, cx)),
            );
        panel("Mezclador de audio", body, cx)
    }

    fn destinations_panel(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.live.stream.is_some();
        let rows = Destination::ALL.map(|destination| {
            let selected = self.destination == destination;
            let ready = self.has_key(destination, cx);
            let logo = match destination.logo() {
                Some(path) => img(path).flex_none().size(px(18.)).into_any_element(),
                None => icon("radio").into_any_element(),
            };
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .child(logo)
                .child(
                    v_flex().flex_1().child(div().text_sm().child(destination.name())).child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(if ready { "Listo" } else { "Falta la clave de emisión" }),
                    ),
                )
                .child(
                    div().debug_selector(move || format!("destination-{}", destination.name())).child(
                    Switch::new(("destination", destination as usize))
                        .checked(selected)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.destination = destination;
                            this.save_settings(cx);
                            cx.notify();
                        })),
                ))
        });
        let fields = v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1()
            .children(
                (self.destination == Destination::Custom).then(|| div().debug_selector(|| "server".into()).child(Input::new(&self.server).small().disabled(busy))),
            )
            .child(div().debug_selector(|| "key".into()).child(Input::new(&self.keys[self.destination as usize]).small().disabled(busy)));
        let body = v_flex()
            .size_full()
            .child(v_flex().id("destinations").debug_selector(|| "destinations".into()).flex_1().min_h_0().overflow_y_scroll().children(rows))
            .child(fields);
        panel("Destinos", body, cx)
    }

    fn controls_panel(&self, cx: &mut Context<Self>) -> Div {
        let live = if self.live.stream.is_some() {
            Button::new("end-live").debug_selector(|| "end-live".into())
                .danger()
                .w_full()
                .label("Detener transmisión")
                .on_click(cx.listener(|this, _, _, cx| this.end(Kind::Live, cx)))
        } else {
            Button::new("go-live").debug_selector(|| "go-live".into())
                .primary()
                .w_full()
                .icon(icon("radio"))
                .label("Iniciar transmisión")
                .on_click(cx.listener(|this, _, window, cx| this.go_live(window, cx)))
        };
        let record = if self.recording.stream.is_some() {
            Button::new("end-record").debug_selector(|| "end-record".into())
                .danger()
                .w_full()
                .label("Detener grabación")
                .on_click(cx.listener(|this, _, _, cx| this.end(Kind::Record, cx)))
        } else {
            Button::new("record").debug_selector(|| "record".into())
                .outline()
                .w_full()
                .icon(icon("record"))
                .label("Iniciar grabación")
                .on_click(cx.listener(|this, _, window, cx| this.record(window, cx)))
        };
        let ready = self.has_key(self.destination, cx);
        let caption = if ready {
            format!("Emitirás a {}", self.destination.name())
        } else {
            "Escribe la clave en Destinos".to_string()
        };
        let busy = self.live.stream.is_some() || self.recording.stream.is_some();
        let outputs = self.show_vertical.then(|| {
            let choice = |id: &'static str, label: &'static str, canvas: Canvas, cx: &mut Context<Self>| {
                Button::new(id).debug_selector(move || id.into())
                    .xsmall()
                    .flex_1()
                    .label(label)
                    .map(|button| if self.output == canvas { button.primary() } else { button.outline() })
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.output = canvas;
                        cx.notify();
                    }))
            };
            h_flex()
                .gap_1()
                .child(choice("out-horizontal", "Horizontal", Canvas::Horizontal, cx))
                .child(choice("out-vertical", "Vertical", Canvas::Vertical, cx))
        });
        let body = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .children(outputs)
            .child(live)
            .child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(if ready { cx.theme().muted_foreground } else { theme::warn() })
                    .child(caption),
            )
            .child(record)
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child("H.264 · 4500 kbps · AAC 160 kbps"),
            );
        panel("Controles", body, cx)
    }

    fn status_bar(&self, cx: &App) -> Div {
        let part = |session: &Session, label: &str| {
            let time = session.since.map(|since| format!("{label} {}", clock(since.elapsed().as_secs())));
            time.into_iter()
                .chain((!session.message.is_empty()).then(|| session.message.clone()))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let mut text = [part(&self.live, "EN VIVO"), part(&self.recording, "REC")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("   |   ");
        if text.is_empty() {
            text = "Sin emisión".into();
        }
        let size = self.source.map(|(width, height)| format!("{width}×{height} · ")).unwrap_or_default();
        h_flex()
            .flex_none()
            .h(px(STATUS_HEIGHT))
            .px_3()
            .gap_3()
            .justify_between()
            .text_xs()
            .text_color(if self.live.since.is_some() { theme::live() } else { cx.theme().muted_foreground })
            .child(div().min_w_0().truncate().child(text))
            .child(div().flex_none().text_color(cx.theme().muted_foreground).child(format!("{size}30 fps")))
    }
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let monitors = Monitor::enumerate().unwrap_or_default();
        let dock = h_flex()
            .flex_none()
            .h(px(DOCK_HEIGHT))
            .p_2()
            .gap_2()
            .items_stretch()
            .child(div().flex_none().w(px(180.)).child(self.scenes_panel(cx)))
            .child(div().flex_1().min_w_0().child(self.sources_panel(&monitors, cx)))
            .child(div().flex_1().min_w_0().child(self.mixer_panel(cx)))
            .child(div().flex_1().min_w_0().child(self.destinations_panel(cx)))
            .child(div().flex_none().w(px(236.)).child(self.controls_panel(cx)));
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.top_bar(cx))
            .child(self.stage(&monitors, window, cx))
            .child(dock)
            .child(self.status_bar(cx))
    }
}
