//! Cintillos en Windows: diseños, animación de entrada y salida, y la cinta de
//! noticias. Las medidas salen del alto de la caja, así que agrandarla agranda la letra.

use super::compositor::rgb_to_bgr;
use super::picture::Fit;
use super::text::{Area, Painter, Surface};
use crate::config::{Canvas, LowerThird, LowerThirdAnimation, LowerThirdDesign, Scene, SourceKind};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use win::text::TextMask;

/// Lo que tarda un cintillo en entrar o salir.
const ANIMATION_SECS: f32 = 0.6;
/// Si el lienzo lleva un rato sin pintarse, la animación sigue donde estaba en vez de saltar.
const MAX_STEP_SECS: f32 = 0.1;

// ---------- Entrada y salida ----------

/// Cuánto se ve cada cintillo de un lienzo: 0 oculto, 1 entero.
#[derive(Default)]
pub struct Poses {
    shown: HashMap<u64, f32>,
    last: Option<Instant>,
}

impl Poses {
    /// Acerca cada cintillo a su estado (visible u oculto). Devuelve si hay que
    /// seguir pintando: alguno se mueve o hay una cinta en marcha.
    pub fn update(&mut self, scene: &Scene, canvas: Canvas, now: Instant) -> bool {
        let elapsed = self.last.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last = Some(now);
        let step = elapsed.min(MAX_STEP_SECS) / ANIMATION_SECS;
        let mut moving = false;
        let mut next = HashMap::new();
        for source in &scene.sources {
            let SourceKind::LowerThird(style) = &source.kind else { continue };
            let target = if source.layout(canvas).visible { 1.0 } else { 0.0 };
            let before = self.shown.get(&source.id).copied().unwrap_or(0.0);
            let shown = if style.animation == LowerThirdAnimation::None {
                target
            } else if before < target {
                (before + step).min(target)
            } else {
                (before - step).max(target)
            };
            moving |= shown != target || (shown > 0.0 && scrolls(style));
            next.insert(source.id, shown);
        }
        self.shown = next;
        moving
    }

    pub fn get(&self, id: u64) -> Option<f32> {
        self.shown.get(&id).copied()
    }
}

/// Si el diseño se mueve solo mientras se ve.
pub fn scrolls(style: &LowerThird) -> bool {
    style.design == LowerThirdDesign::News && !style.subtitle.trim().is_empty()
}

/// El tramo `from..to` de la animación, suavizado al llegar.
fn phase(shown: f32, from: f32, to: f32) -> f32 {
    let t = ((shown - from) / (to - from)).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

// ---------- Dibujo ----------

/// Blanco o casi negro, lo que mejor se lea sobre `rgb`.
fn contrast(rgb: u32) -> u32 {
    let [b, g, r] = rgb_to_bgr(rgb).map(f32::from);
    if 0.299 * r + 0.587 * g + 0.114 * b > 150.0 { 0x14161D } else { 0xFFFFFF }
}

impl Painter {
    /// Pinta `style` en `area` sobre `buf` (BGRA de `size`). `shown` es lo que se
    /// ve (0–1) y `now_ms` mueve la cinta de noticias.
    #[allow(clippy::too_many_arguments)]
    pub fn lower_third(&mut self, buf: &mut [u8], size: (u32, u32), area: Area, style: &LowerThird, shown: f32, opacity: f32, now_ms: u64) {
        if shown <= 0.0 || area.w < 4.0 || area.h < 4.0 {
            return;
        }
        let fade = if style.animation == LowerThirdAnimation::Fade { phase(shown, 0.0, 1.0) } else { 1.0 };
        // Con fundido (o sin animación) todo está ya en su sitio.
        let shown = if style.animation == LowerThirdAnimation::Slide { shown } else { 1.0 };
        let mut out = Surface { buf, w: size.0 as i32, h: size.1 as i32, opacity: opacity * fade };
        let area = self.logo(&mut out, area, style, shown);
        match style.design {
            LowerThirdDesign::Bar => self.bar(&mut out, area, style, shown),
            LowerThirdDesign::Blocks => self.blocks(&mut out, area, style, shown),
            LowerThirdDesign::Pill => self.pill(&mut out, area, style, shown),
            LowerThirdDesign::Line => self.underline(&mut out, area, style, shown),
            LowerThirdDesign::News => self.news(&mut out, area, style, shown, now_ms),
            LowerThirdDesign::Sport => self.sport(&mut out, area, style, shown),
            LowerThirdDesign::Gradient => self.gradient(&mut out, area, style, shown),
            LowerThirdDesign::Neon => self.neon(&mut out, area, style, shown),
            LowerThirdDesign::Glass => self.glass(&mut out, area, style, shown),
            LowerThirdDesign::Frame => self.frame(&mut out, area, style, shown),
            LowerThirdDesign::Picture => self.own_picture(&mut out, area, style, shown),
        }
    }

    /// Pone el logo a la izquierda y devuelve la caja que queda para el diseño.
    /// La cápsula lo lleva dentro de su círculo.
    fn logo(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) -> Area {
        if style.design == LowerThirdDesign::Pill {
            return area;
        }
        let news = style.design == LowerThirdDesign::News;
        let (size, gap) = if news { (0.8, 0.35) } else { (1.0, 0.12) };
        let Some(logo) = self.pictures.get(&style.logo, area.w * 0.35, area.h * size, Fit::Contain) else { return area };
        let (w, h) = (logo.width as f32, logo.height as f32);
        let slot = w + area.h * gap;
        let mut y = area.y + (area.h - h) / 2.0;
        if news {
            // Forma parte de la cinta: mismo fondo y sube con ella.
            let drop = area.h * (1.0 - phase(shown, 0.0, 1.0));
            y += drop;
            out.fill(Area { y: area.y + drop, w: slot, ..area }, area, style.bg_rgb, style.bg_opacity, 0.0);
            out.picture(&logo, area.x + (slot - w) / 2.0, y, area, 0.0, 1.0);
        } else {
            out.picture(&logo, area.x, y, area, 0.0, phase(shown, 0.0, 0.5));
        }
        Area { x: area.x + slot, w: area.w - slot, ..area }
    }

    fn sport(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let pad = area.h * 0.2;
        let skew = area.h * 0.22;
        let alone = style.subtitle.trim().is_empty();
        let top = if alone { area.h } else { area.h * 0.6 };
        let max_w = area.w - pad * 2.0 - skew * 2.0;
        let title = self.fitted(&style.title.to_uppercase(), style.font, 900, top * if alone { 0.5 } else { 0.64 }, max_w);
        let detail = self.fitted(&style.subtitle, style.font, 600, (area.h - top) * 0.58, max_w - skew);
        // Una franja inclinada que entra desde la izquierda.
        let slanted = |out: &mut Surface, x: f32, y: f32, w: f32, h: f32, rgb: u32, opacity: f32| {
            let lean = skew * h / area.h;
            out.shade(Area::new(x, y, w, h), area, |px, py| {
                let left = lean * (1.0 - py / h);
                let cover = (px - left + 0.5).clamp(0.0, 1.0) * (left + w - lean - px + 0.5).clamp(0.0, 1.0);
                (rgb, opacity * cover)
            });
        };
        let (first, second) = (phase(shown, 0.0, 0.7), phase(shown, 0.3, 1.0));
        if let Some(mask) = detail {
            let w = (mask.width as f32 + pad * 2.0 + skew).min(area.w);
            let x = area.x - (w + skew) * (1.0 - second);
            slanted(out, x, area.y + top, w, area.h - top, style.accent_rgb, 1.0);
            out.text(&mask, x + pad + skew * 0.4, area.y + top + (area.h - top - mask.height as f32) / 2.0, area, contrast(style.accent_rgb), 1.0);
        }
        if let Some(mask) = title {
            let shift = if alone { 0.0 } else { skew * (1.0 - top / area.h) };
            let edge = area.h * 0.1;
            let lean = skew * top / area.h;
            let w = (mask.width as f32 + pad * 2.0 + lean + edge).min(area.w - shift);
            let x = area.x + shift - (w + skew) * (1.0 - first);
            slanted(out, x, area.y, w, top, style.accent_rgb, 1.0);
            slanted(out, x + edge, area.y, w - edge, top, style.bg_rgb, style.bg_opacity);
            out.text(&mask, x + edge + pad + lean * 0.5, area.y + (top - mask.height as f32) / 2.0, area, style.rgb, 1.0);
        }
    }

    /// Las dos líneas y la caja que las envuelve con `pad` a los lados.
    fn boxed(&mut self, area: Area, style: &LowerThird, pad: f32) -> ([Option<Arc<TextMask>>; 2], Area) {
        let lines = self.two_lines(style, area.h, area.w - pad * 2.0);
        let w = (Self::widest(&lines) + pad * 2.0).min(area.w);
        (lines, Area { w, ..area })
    }

    fn gradient(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let pad = area.h * 0.34;
        let (lines, full) = self.boxed(area, style, pad);
        let (open, appear) = (phase(shown, 0.0, 0.8), phase(shown, 0.4, 1.0));
        let body = Area { w: full.w * open, ..full };
        let ([b0, g0, r0], [b1, g1, r1]) = (rgb_to_bgr(style.accent_rgb).map(f32::from), rgb_to_bgr(style.bg_rgb).map(f32::from));
        out.shade(body, body, |x, y| {
            let t = (x / full.w).clamp(0.0, 1.0);
            let mix = |a: f32, b: f32| (a + (b - a) * t) as u32;
            let rgb = mix(r0, r1) << 16 | mix(g0, g1) << 8 | mix(b0, b1);
            (rgb, body.coverage(x, y, area.h * 0.2) * (1.0 + (style.bg_opacity - 1.0) * t))
        });
        Self::stack(out, &lines, area.x + pad - area.h * 0.3 * (1.0 - appear), full, body, style.rgb, appear);
    }

    fn neon(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        // El resplandor necesita aire alrededor del borde.
        let (glow, pad) = (area.h * 0.12, area.h * 0.3);
        let inner = Area::new(area.x + glow, area.y + glow, area.w - glow * 2.0, area.h - glow * 2.0);
        let (lines, body) = self.boxed(inner, style, pad);
        // Parpadea al encenderse, como un tubo.
        let light = phase(shown, 0.0, 1.0) * if (0.25..0.35).contains(&shown) || (0.5..0.56).contains(&shown) { 0.35 } else { 1.0 };
        let (tube, corner) = ((area.h * 0.022).max(1.0), area.h * 0.16);
        let halo = Area::new(body.x - glow, body.y - glow, body.w + glow * 2.0, body.h + glow * 2.0);
        out.fill(body, body, style.bg_rgb, style.bg_opacity * phase(shown, 0.0, 0.5), corner);
        out.shade(halo, area, |x, y| {
            let d = body.distance(x - glow, y - glow, corner).abs();
            let spread = (1.0 - d / glow).clamp(0.0, 1.0);
            let core = (tube - d + 0.5).clamp(0.0, 1.0);
            (style.accent_rgb, light * (spread * spread * 0.55 + core).min(1.0))
        });
        // El centro del tubo, casi blanco.
        out.shade(body, area, |x, y| {
            let d = body.distance(x, y, corner).abs();
            (0xFFFFFF, light * 0.75 * (tube * 0.45 - d + 0.5).clamp(0.0, 1.0))
        });
        Self::stack(out, &lines, body.x + pad, body, body, style.rgb, light);
    }

    fn glass(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let pad = area.h * 0.3;
        let (lines, body) = self.boxed(area, style, pad);
        let (appear, corner) = (phase(shown, 0.0, 0.8), area.h * 0.22);
        let edge = (area.h * 0.012).max(1.0);
        out.blur(body, area.h * 0.1, corner, appear);
        // Un velo del color de fondo, un brillo arriba y el canto iluminado.
        out.fill(body, body, style.bg_rgb, style.bg_opacity * 0.4 * appear, corner);
        out.shade(body, body, |x, y| {
            let rim = (edge - body.distance(x, y, corner).abs() + 0.5).clamp(0.0, 1.0) * 0.45;
            (0xFFFFFF, appear * body.coverage(x, y, corner) * (0.16 * (1.0 - y / body.h)).max(rim))
        });
        let text = phase(shown, 0.3, 1.0);
        let dot = Area::new(body.x + pad * 0.42, body.y + body.h * 0.28, area.h * 0.035, body.h * 0.44 * text);
        out.fill(dot, body, style.accent_rgb, text, dot.w / 2.0);
        Self::stack(out, &lines, body.x + pad, body, body, style.rgb, text);
    }

    fn frame(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let pad = area.h * 0.3;
        let (lines, body) = self.boxed(area, style, pad);
        let line = (area.h * 0.035).max(2.0);
        out.fill(body, body, style.bg_rgb, style.bg_opacity * 0.6 * phase(shown, 0.2, 1.0), 0.0);
        // Dos trazos salen de esquinas opuestas y se encuentran.
        let (across, down) = (phase(shown, 0.0, 0.55), phase(shown, 0.3, 0.9));
        let (w, h) = (body.w * across, body.h * down);
        let (right, bottom) = (body.x + body.w, body.y + body.h);
        for side in [
            Area::new(body.x, body.y, w, line),
            Area::new(right - w, bottom - line, w, line),
            Area::new(body.x, bottom - h, line, h),
            Area::new(right - line, body.y, line, h),
        ] {
            out.fill(side, body, style.accent_rgb, 1.0, 0.0);
        }
        Self::stack(out, &lines, body.x + pad, body, body, style.rgb, phase(shown, 0.4, 1.0));
    }

    /// Diseño «Mi imagen»: el archivo elegido llena la caja y el texto va encima.
    fn own_picture(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let (slide, appear) = (phase(shown, 0.0, 0.8), phase(shown, 0.4, 1.0));
        let x = area.x - area.w * (1.0 - slide);
        match self.pictures.get(&style.background, area.w, area.h, Fit::Stretch) {
            Some(picture) => out.picture(&picture, x, area.y, area, 0.0, 1.0),
            // Sin imagen todavía (o no se puede leer), un panel liso.
            None => out.fill(Area { x, ..area }, area, style.bg_rgb, style.bg_opacity, 0.0),
        }
        let start = area.w * style.text_start.clamp(0.0, 0.9);
        let lines = self.two_lines(style, area.h, area.w - start - area.h * 0.15);
        Self::stack(out, &lines, area.x + start, area, area, style.rgb, appear);
    }

    /// Nombre y detalle para una altura `h`, sin pasar de `max_w`.
    fn two_lines(&mut self, style: &LowerThird, h: f32, max_w: f32) -> [Option<Arc<TextMask>>; 2] {
        // Una sola línea puede ser mayor.
        let alone = style.title.trim().is_empty() || style.subtitle.trim().is_empty();
        let (big, small) = if alone { (0.48, 0.4) } else { (0.38, 0.24) };
        [
            self.fitted(&style.title, style.font, 700, h * big, max_w),
            self.fitted(&style.subtitle, style.font, 400, h * small, max_w),
        ]
    }

    /// Las dos líneas, una bajo otra y centradas en vertical.
    #[allow(clippy::too_many_arguments)]
    fn stack(out: &mut Surface, lines: &[Option<Arc<TextMask>>; 2], x: f32, area: Area, clip: Area, rgb: u32, opacity: f32) {
        let total: f32 = lines.iter().flatten().map(|m| m.height as f32).sum();
        let mut y = area.y + (area.h - total) / 2.0;
        for (mask, strength) in lines.iter().zip([1.0, 0.85]) {
            let Some(mask) = mask else { continue };
            out.text(mask, x, y, clip, rgb, opacity * strength);
            y += mask.height as f32;
        }
    }

    fn widest(lines: &[Option<Arc<TextMask>>; 2]) -> f32 {
        lines.iter().flatten().map(|m| m.width as f32).fold(0.0, f32::max)
    }

    fn bar(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let (strip, pad) = (area.h * 0.08, area.h * 0.24);
        let lines = self.two_lines(style, area.h, area.w - strip - pad * 2.0);
        let width = (Self::widest(&lines) + pad * 2.0).min(area.w - strip);
        // Primero crece la franja y luego sale el panel de detrás de ella.
        let (grow, slide) = (phase(shown, 0.0, 0.45), phase(shown, 0.25, 1.0));
        let clip = Area::new(area.x + strip, area.y, width, area.h);
        let panel = Area { x: clip.x - width * (1.0 - slide), ..clip };
        out.fill(panel, clip, style.bg_rgb, style.bg_opacity, 0.0);
        Self::stack(out, &lines, panel.x + pad, panel, clip, style.rgb, 1.0);
        let h = area.h * grow;
        let strip = Area::new(area.x, area.y + (area.h - h) / 2.0, strip, h);
        out.fill(strip, strip, style.accent_rgb, 1.0, 0.0);
    }

    fn blocks(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let pad = area.h * 0.2;
        let alone = style.subtitle.trim().is_empty();
        let top = if alone { area.h } else { area.h * 0.6 };
        let title = self.fitted(&style.title, style.font, 700, top * if alone { 0.5 } else { 0.66 }, area.w - pad * 2.0);
        let detail = self.fitted(&style.subtitle, style.font, 600, (area.h - top) * 0.6, area.w - pad * 2.0);
        let rows = [
            (title, area.y, top, style.bg_rgb, style.bg_opacity, style.rgb, phase(shown, 0.0, 0.7)),
            (detail, area.y + top, area.h - top, style.accent_rgb, 1.0, contrast(style.accent_rgb), phase(shown, 0.3, 1.0)),
        ];
        for (mask, y, h, bg, bg_opacity, rgb, slide) in rows {
            let Some(mask) = mask else { continue };
            let clip = Area::new(area.x, y, (mask.width as f32 + pad * 2.0).min(area.w), h);
            let x = area.x - clip.w * (1.0 - slide);
            out.fill(Area { x, ..clip }, clip, bg, bg_opacity, 0.0);
            out.text(&mask, x + pad, y + (h - mask.height as f32) / 2.0, clip, rgb, 1.0);
        }
    }

    fn pill(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let (h, gap) = (area.h, area.h * 0.2);
        let lines = self.two_lines(style, h, area.w - h - gap - h * 0.45);
        let full = (h + gap + Self::widest(&lines) + h * 0.45).min(area.w);
        // Aparece el círculo y la cápsula se estira hacia la derecha.
        let (pop, open) = (phase(shown, 0.0, 0.45), phase(shown, 0.3, 1.0));
        let body = Area::new(area.x, area.y, h + (full - h) * open, h);
        out.fill(body, body, style.bg_rgb, style.bg_opacity * pop, h / 2.0);
        // El texto no pisa la curva del extremo mientras se abre.
        let clip = Area { w: (body.w - h * 0.2).max(0.0), ..body };
        Self::stack(out, &lines, area.x + h + gap, area, clip, style.rgb, open);
        let d = h * 0.8 * pop;
        let circle = Area::new(area.x + (h - d) / 2.0, area.y + (h - d) / 2.0, d, d);
        out.fill(circle, circle, style.accent_rgb, 1.0, d / 2.0);
        let photo = self.pictures.is_opaque(&style.logo);
        // Una foto llena el círculo; un logo recortado cabe entero dentro.
        let (side, fit) = if photo { (h * 0.8, Fit::Cover) } else { (h * 0.54, Fit::Contain) };
        if let Some(logo) = self.pictures.get(&style.logo, side, side, fit) {
            let (x, y) = (area.x + (h - logo.width as f32) / 2.0, area.y + (h - logo.height as f32) / 2.0);
            out.picture(&logo, x, y, circle, d / 2.0, pop);
            return;
        }
        let initial: String = style.title.trim().chars().take(1).flat_map(char::to_uppercase).collect();
        if let Some(mask) = self.line(&initial, style.font, 700, h * 0.42) {
            let (x, y) = (area.x + (h - mask.width as f32) / 2.0, area.y + (h - mask.height as f32) / 2.0);
            out.text(&mask, x, y, circle, contrast(style.accent_rgb), pop);
        }
    }

    fn underline(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32) {
        let rule = (area.h * 0.035).max(2.0);
        let title = self.fitted(&style.title, style.font, 700, area.h * 0.4, area.w);
        let detail = self.fitted(&style.subtitle, style.font, 400, area.h * 0.25, area.w);
        let width = [&title, &detail].into_iter().flatten().map(|m| m.width as f32).fold(0.0, f32::max).min(area.w);
        // La raya se extiende y las líneas salen de ella: una sube y otra baja.
        let (grow, rise) = (phase(shown, 0.0, 0.5), phase(shown, 0.35, 1.0));
        let y = area.y + area.h * 0.58;
        let shadow = (area.h * 0.02).max(1.0);
        let above = Area::new(area.x, area.y - area.h, area.w + shadow, y - area.y + area.h);
        let below = Area::new(area.x, y + rule, area.w + shadow, area.h);
        let mut text = |mask: &Option<Arc<TextMask>>, ty: f32, clip: Area| {
            let Some(mask) = mask else { return };
            // Sin fondo, la sombra es lo que la hace legible sobre el vídeo.
            out.text(mask, area.x + shadow, ty + shadow, clip, 0x000000, 0.6);
            out.text(mask, area.x, ty, clip, style.rgb, 1.0);
        };
        let th = title.as_ref().map_or(0.0, |m| m.height as f32);
        let dh = detail.as_ref().map_or(0.0, |m| m.height as f32);
        text(&title, y - th * rise, above);
        text(&detail, y + rule - dh * (1.0 - rise), below);
        let line = Area::new(area.x, y, width * grow, rule);
        out.fill(line, line, style.accent_rgb, 1.0, 0.0);
    }

    fn news(&mut self, out: &mut Surface, area: Area, style: &LowerThird, shown: f32, now_ms: u64) {
        let pad = area.h * 0.35;
        let y = area.y + area.h * (1.0 - phase(shown, 0.0, 1.0));
        let band = Area { y, ..area };
        out.fill(band, area, style.bg_rgb, style.bg_opacity, 0.0);
        let label = self.fitted(&style.title, style.font, 700, area.h * 0.46, area.w * 0.4);
        let label_w = label.as_ref().map_or(0.0, |m| m.width as f32 + pad * 2.0);
        if let Some(ticker) = self.line(&style.subtitle, style.font, 600, area.h * 0.46) {
            let lane = Area::new(area.x + label_w, area.y, area.w - label_w, area.h);
            // El texto se repite con un hueco; si es corto, el hueco llena la cinta.
            let period = f64::from((ticker.width as f32 + area.h * 2.0).max(lane.w));
            let speed = f64::from(area.h * 1.8);
            let offset = (now_ms as f64 / 1000.0 * speed) % period;
            let mut x = f64::from(lane.x) - offset;
            while x < f64::from(lane.x + lane.w) {
                out.text(&ticker, x as f32, y + (area.h - ticker.height as f32) / 2.0, lane, style.rgb, 1.0);
                x += period;
            }
        }
        if let Some(label) = label {
            let block = Area::new(area.x, y, label_w, area.h);
            out.fill(block, area, style.accent_rgb, 1.0, 0.0);
            out.text(&label, area.x + pad, y + (area.h - label.height as f32) / 2.0, area, contrast(style.accent_rgb), 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Source;
    use std::time::Duration;

    const SIZE: (u32, u32) = (640, 360);
    const AREA: Area = Area { x: 40.0, y: 240.0, w: 400.0, h: 80.0 };

    fn paint(style: &LowerThird, shown: f32, now_ms: u64) -> Vec<u8> {
        let mut buf = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        Painter::default().lower_third(&mut buf, SIZE, AREA, style, shown, 1.0, now_ms);
        buf
    }

    fn lit(buf: &[u8]) -> usize {
        buf.chunks_exact(4).filter(|px| px[..3] != [0, 0, 0]).count()
    }

    #[test]
    fn every_design_draws_inside_its_box_and_nothing_when_hidden() {
        for design in LowerThirdDesign::ALL {
            let style = LowerThird { design, title: "Iván Ñandú".into(), subtitle: "Un texto muy largo ".repeat(20), ..Default::default() };
            assert_eq!(lit(&paint(&style, 0.0, 0)), 0, "{design:?} oculto");
            let buf = paint(&style, 1.0, 0);
            assert!(lit(&buf) > 1000, "{design:?} se ve");
            for (i, px) in buf.chunks_exact(4).enumerate() {
                let (x, y) = ((i as u32 % SIZE.0) as f32, (i as u32 / SIZE.0) as f32);
                // Dos píxeles de margen: la sombra del diseño sin fondo.
                let inside = x >= AREA.x - 1.0 && x <= AREA.x + AREA.w + 2.0 && y >= AREA.y - 1.0 && y <= AREA.y + AREA.h + 2.0;
                assert!(inside || px[..3] == [0, 0, 0], "{design:?} se sale en {x},{y}");
            }
        }
    }

    #[test]
    fn own_images_are_drawn_and_missing_ones_are_ignored() {
        let path = std::env::temp_dir().join(format!("vanlive-{}-cintillo.png", std::process::id()));
        image::RgbaImage::from_pixel(60, 30, image::Rgba([0, 255, 0, 255])).save(&path).unwrap();
        let green = |buf: &[u8]| buf.chunks_exact(4).filter(|px| px[..3] == [0, 255, 0]).count();
        let file = path.to_string_lossy().to_string();
        let results: Vec<_> = LowerThirdDesign::ALL
            .into_iter()
            .map(|design| {
                let style = LowerThird { design, ..LowerThird::default() };
                let own = LowerThird { logo: file.clone(), background: file.clone(), ..style.clone() };
                let gone = LowerThird { logo: "no-existe.png".into(), background: "no-existe.png".into(), ..style.clone() };
                (design, green(&paint(&own, 1.0, 0)), paint(&own, 0.0, 0), paint(&gone, 1.0, 0) == paint(&style, 1.0, 0))
            })
            .collect();
        std::fs::remove_file(&path).unwrap();
        for (design, pixels, hidden, same) in results {
            assert!(pixels > 100, "{design:?}: se ve la imagen ({pixels})");
            assert_eq!(lit(&hidden), 0, "{design:?}: oculto no pinta nada");
            assert!(same, "{design:?}: sin archivo queda como sin imagen");
        }
    }

    #[test]
    fn empty_texts_and_tiny_boxes_do_not_panic() {
        for design in LowerThirdDesign::ALL {
            for (title, subtitle) in [("", ""), ("Ana", ""), ("", "Detalle")] {
                let style = LowerThird { design, title: title.into(), subtitle: subtitle.into(), ..Default::default() };
                for area in [AREA, Area::new(-50.0, -20.0, 60.0, 8.0), Area::new(630.0, 350.0, 900.0, 300.0)] {
                    let mut buf = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
                    for shown in [0.1, 0.5, 1.0] {
                        Painter::default().lower_third(&mut buf, SIZE, area, &style, shown, 1.0, 1234);
                    }
                }
            }
        }
    }

    #[test]
    fn only_the_news_band_moves_by_itself() {
        for design in LowerThirdDesign::ALL {
            let style = LowerThird { design, ..Default::default() };
            assert_eq!(paint(&style, 1.0, 0) != paint(&style, 1.0, 500), design == LowerThirdDesign::News, "{design:?}");
        }
    }

    #[test]
    fn showing_and_hiding_is_animated() {
        let mut scene = Scene::new("Prueba");
        scene.sources.push(Source::new("Cintillo", SourceKind::LowerThird(LowerThird::default()), (1920, 1080)));
        let id = scene.sources[0].id;
        let mut poses = Poses::default();
        let mut now = Instant::now();
        assert!(poses.update(&scene, Canvas::Main, now), "empieza a entrar");
        let mut run = |poses: &mut Poses, scene: &Scene, frames: u32| {
            let mut moving = false;
            for _ in 0..frames {
                now += Duration::from_millis(33);
                moving = poses.update(scene, Canvas::Main, now);
            }
            moving
        };
        assert!(run(&mut poses, &scene, 5));
        assert!((0.1..0.9).contains(&poses.get(id).unwrap()), "a medio entrar");
        assert!(!run(&mut poses, &scene, 30), "quieto: no gasta CPU");
        assert_eq!(poses.get(id), Some(1.0));
        scene.sources[0].visible = false;
        assert!(run(&mut poses, &scene, 5), "sale animado");
        assert!(!run(&mut poses, &scene, 30));
        assert_eq!(poses.get(id), Some(0.0));
        // Sin animación, de golpe.
        scene.sources[0].visible = true;
        scene.sources[0].kind = SourceKind::LowerThird(LowerThird { animation: LowerThirdAnimation::None, ..Default::default() });
        assert!(!run(&mut poses, &scene, 1));
        assert_eq!(poses.get(id), Some(1.0));
    }

    /// Lámina con todos los diseños, para revisarlos a ojo:
    /// `MIDULIVE_SHEET=ruta.png cargo test lower_third_sheet -- --ignored`.
    #[test]
    #[ignore = "escribe un PNG para revisarlo a mano"]
    fn lower_third_sheet() {
        let Some(path) = std::env::var_os("MIDULIVE_SHEET") else { return };
        let (w, h) = (1920u32, 2300u32);
        // Un logo con transparencia y un fondo propio dentro de un lienzo casi vacío.
        let dir = std::env::temp_dir();
        let (logo, back) = (dir.join("vanlive-lamina-logo.png"), dir.join("vanlive-lamina-fondo.png"));
        image::RgbaImage::from_fn(400, 400, |x, y| {
            let (dx, dy) = (x as f32 - 200.0, y as f32 - 200.0);
            let d = dx.hypot(dy);
            image::Rgba(if d > 195.0 { [0; 4] } else if d > 150.0 || dx.abs() < 25.0 || dy.abs() < 25.0 { [255, 180, 0, 255] } else { [20, 30, 60, 255] })
        })
        .save(&logo)
        .unwrap();
        image::RgbaImage::from_fn(1920, 1080, |x, y| {
            let inside = (100..1300).contains(&x) && (850..1030).contains(&y) && x + (y - 850) < 1300;
            image::Rgba(if inside { [(x / 8) as u8, 40, 160, 235] } else { [0; 4] })
        })
        .save(&back)
        .unwrap();
        let mut buf: Vec<u8> = (0..w * h).flat_map(|i| [(90 + (i % w) / 20) as u8, 110, (70 + (i / w) / 12) as u8, 255]).collect();
        let mut painter = Painter::default();
        for (row, design) in LowerThirdDesign::ALL.into_iter().enumerate() {
            let news = design == LowerThirdDesign::News;
            let style = LowerThird {
                design,
                title: if news { "ÚLTIMA HORA" } else { "Iván Muñoz" }.into(),
                subtitle: if news { "Van.Live Studio ya tiene cintillos en Windows · Pruébalos en tu próximo directo" } else { "Ingeniero de sistemas" }.into(),
                background: back.to_string_lossy().into(),
                text_start: 0.12,
                ..Default::default()
            };
            for (col, shown) in [0.45, 1.0].into_iter().enumerate() {
                let style = LowerThird { logo: if col == 0 { logo.to_string_lossy().into() } else { String::new() }, ..style.clone() };
                let shown = if col == 0 { 1.0 } else { shown };
                let area = Area::new(40.0 + col as f32 * 960.0, 30.0 + row as f32 * 205.0, 880.0, if news { 81.0 } else { 151.0 });
                painter.lower_third(&mut buf, (w, h), area, &style, shown, 1.0, 1000);
            }
        }
        buf.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
        image::save_buffer(path, &buf, w, h, image::ColorType::Rgba8).unwrap();
    }
}
