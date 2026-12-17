//! Texto en Windows: las fuentes «Texto» y «Cuenta atrás», y lo que comparten
//! con los cintillos. Las letras las dibuja el sistema (`win::text`).

use super::picture::{Picture, Pictures};
use super::compositor::{blend_pixel, rgb_to_bgr, rounded_box_sdf};
use crate::config::{Countdown, CountdownFont, CountdownWeight, contain};
use std::collections::HashMap;
use std::sync::Arc;
use win::text::{TextMask, measure_line, render_line};

/// Textos guardados antes de vaciar la caché.
const MAX_CACHED: usize = 64;
/// Grosor de la fuente «Texto».
const TEXT_WEIGHT: i32 = 700;

#[derive(Clone, Copy)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Distancia al borde redondeado (negativa dentro) desde un punto relativo a la esquina.
    pub fn distance(&self, x: f32, y: f32, radius: f32) -> f32 {
        let (hw, hh) = (self.w / 2.0, self.h / 2.0);
        rounded_box_sdf((x - hw).abs(), (y - hh).abs(), hw, hh, radius.min(hw).min(hh))
    }

    /// Cuánto cubre ese píxel (0–1) el rectángulo redondeado.
    pub fn coverage(&self, x: f32, y: f32, radius: f32) -> f32 {
        (0.5 - self.distance(x, y, radius)).clamp(0.0, 1.0)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TextKey {
    text: String,
    family: &'static str,
    weight: i32,
    size: u32,
}

/// Dibuja textos y cintillos; guarda los textos ya dibujados.
#[derive(Default)]
pub struct Painter {
    texts: HashMap<TextKey, Option<Arc<TextMask>>>,
    pub pictures: Pictures,
}

pub fn family(font: CountdownFont) -> &'static str {
    match font {
        CountdownFont::System => "Segoe UI",
        CountdownFont::Rounded => "Arial Rounded MT Bold",
        // Georgia no: sus cifras tienen anchos distintos y la cuenta atrás bailaría.
        CountdownFont::Serif => "Cambria",
        CountdownFont::Mono => "Consolas",
    }
}

pub struct Surface<'a> {
    pub buf: &'a mut [u8],
    pub w: i32,
    pub h: i32,
    pub opacity: f32,
}

impl Surface<'_> {
    /// Píxeles de `area` dentro de `clip` y del lienzo: `(x0, y0, x1, y1)`.
    fn bounds(&self, area: Area, clip: Area) -> (i32, i32, i32, i32) {
        let x0 = area.x.max(clip.x).max(0.0).round() as i32;
        let y0 = area.y.max(clip.y).max(0.0).round() as i32;
        let x1 = ((area.x + area.w).min(clip.x + clip.w).round() as i32).min(self.w);
        let y1 = ((area.y + area.h).min(clip.y + clip.h).round() as i32).min(self.h);
        (x0, y0, x1, y1)
    }

    /// Rectángulo de esquinas suaves.
    pub fn fill(&mut self, area: Area, clip: Area, rgb: u32, opacity: f32, radius: f32) {
        let (x0, y0, x1, y1) = self.bounds(area, clip);
        let [b, g, r] = rgb_to_bgr(rgb);
        let alpha = (self.opacity * opacity).clamp(0.0, 1.0) * 255.0;
        let (hw, hh) = (area.w / 2.0, area.h / 2.0);
        let radius = radius.min(hw).min(hh);
        for y in y0..y1 {
            for x in x0..x1 {
                let cover = if radius > 0.5 {
                    let (dx, dy) = ((x as f32 + 0.5 - area.x - hw).abs(), (y as f32 + 0.5 - area.y - hh).abs());
                    (0.5 - rounded_box_sdf(dx, dy, hw, hh, radius)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let at = (y as usize * self.w as usize + x as usize) * 4;
                blend_pixel(&mut self.buf[at..at + 4], b, g, r, (alpha * cover) as u32);
            }
        }
    }

    /// Pinta cada píxel de `area` con el color y la opacidad que dé `shade`
    /// para su centro, relativo a la esquina de `area`.
    pub fn shade(&mut self, area: Area, clip: Area, shade: impl Fn(f32, f32) -> (u32, f32)) {
        let (x0, y0, x1, y1) = self.bounds(area, clip);
        for y in y0..y1 {
            for x in x0..x1 {
                let (rgb, alpha) = shade(x as f32 + 0.5 - area.x, y as f32 + 0.5 - area.y);
                let alpha = (self.opacity * alpha).clamp(0.0, 1.0) * 255.0;
                if alpha >= 1.0 {
                    let [b, g, r] = rgb_to_bgr(rgb);
                    let at = (y as usize * self.w as usize + x as usize) * 4;
                    blend_pixel(&mut self.buf[at..at + 4], b, g, r, alpha as u32);
                }
            }
        }
    }

    /// Imagen con su esquina en `(x, y)`; `radius` redondea las de `clip`.
    pub fn picture(&mut self, picture: &Picture, x: f32, y: f32, clip: Area, radius: f32, opacity: f32) {
        let (x, y) = (x.round(), y.round());
        let (x0, y0, x1, y1) = self.bounds(Area::new(x, y, picture.width as f32, picture.height as f32), clip);
        let opacity = (self.opacity * opacity).clamp(0.0, 1.0);
        for py in y0..y1 {
            for px in x0..x1 {
                let cover = if radius > 0.5 { clip.coverage(px as f32 + 0.5 - clip.x, py as f32 + 0.5 - clip.y, radius) } else { 1.0 };
                let strength = (opacity * cover * 255.0) as u32;
                let from = ((py - y as i32) as usize * picture.width as usize + (px - x as i32) as usize) * 4;
                let source = &picture.pixels[from..from + 4];
                let rest = 255 * 255 - u32::from(source[3]) * strength;
                let at = (py as usize * self.w as usize + px as usize) * 4;
                for c in 0..3 {
                    let sum = u32::from(source[c]) * strength * 255 + u32::from(self.buf[at + c]) * rest;
                    self.buf[at + c] = ((sum + 32_512) / 65_025).min(255) as u8;
                }
            }
        }
    }

    /// Desenfoca lo ya pintado dentro de `area`, con esquinas redondeadas.
    pub fn blur(&mut self, area: Area, radius: f32, corner: f32, opacity: f32) {
        let (x0, y0, x1, y1) = self.bounds(area, area);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let stride = self.w as usize * 4;
        let row_at = |y: usize| (y0 as usize + y) * stride + x0 as usize * 4;
        let mut pixels: Vec<[u8; 3]> = Vec::with_capacity(w * h);
        for y in 0..h {
            pixels.extend(self.buf[row_at(y)..row_at(y) + w * 4].chunks_exact(4).map(|px| [px[0], px[1], px[2]]));
        }
        // Dos pasadas de media en cada sentido se parecen mucho a un desenfoque gaussiano.
        let radius = radius.round().max(1.0) as usize;
        for _ in 0..2 {
            (0..h).for_each(|y| box_blur(&mut pixels, y * w, 1, w, radius));
            (0..w).for_each(|x| box_blur(&mut pixels, x, w, h, radius));
        }
        let opacity = (self.opacity * opacity).clamp(0.0, 1.0);
        for y in 0..h {
            for x in 0..w {
                let cover = area.coverage((x0 + x as i32) as f32 + 0.5 - area.x, (y0 + y as i32) as f32 + 0.5 - area.y, corner);
                let at = row_at(y) + x * 4;
                let [b, g, r] = pixels[y * w + x];
                blend_pixel(&mut self.buf[at..at + 4], b, g, r, (opacity * cover * 255.0) as u32);
            }
        }
    }

    pub fn text(&mut self, mask: &TextMask, x: f32, y: f32, clip: Area, rgb: u32, opacity: f32) {
        let (x, y) = (x.round(), y.round());
        let (x0, y0, x1, y1) = self.bounds(Area::new(x, y, mask.width as f32, mask.height as f32), clip);
        let [b, g, r] = rgb_to_bgr(rgb);
        let alpha = ((self.opacity * opacity).clamp(0.0, 1.0) * 255.0) as u32;
        for py in y0..y1 {
            let row = (py - y as i32) as usize * mask.width as usize;
            for px in x0..x1 {
                let cover = u32::from(mask.alpha[row + (px - x as i32) as usize]);
                if cover > 0 {
                    let at = (py as usize * self.w as usize + px as usize) * 4;
                    blend_pixel(&mut self.buf[at..at + 4], b, g, r, cover * alpha / 255);
                }
            }
        }
    }
}

/// Media móvil de `count` píxeles que empiezan en `start`, separados `step`.
fn box_blur(pixels: &mut [[u8; 3]], start: usize, step: usize, count: usize, radius: usize) {
    let line: Vec<[u8; 3]> = (0..count).map(|i| pixels[start + i * step]).collect();
    let at = |i: isize| line[i.clamp(0, count as isize - 1) as usize].map(u32::from);
    let (radius, size) = (radius as isize, radius as u32 * 2 + 1);
    let mut sum = [0u32; 3];
    for i in -radius..=radius {
        let px = at(i);
        (0..3).for_each(|c| sum[c] += px[c]);
    }
    for i in 0..count {
        pixels[start + i * step] = sum.map(|s| (s / size) as u8);
        let (enter, leave) = (at(i as isize + radius + 1), at(i as isize - radius));
        (0..3).for_each(|c| sum[c] = sum[c] + enter[c] - leave[c]);
    }
}

/// Ancho y alto de un texto de una o varias líneas. Vacío, el hueco de una letra.
fn measure(text: &str, font: CountdownFont, weight: i32, size: f32) -> (f32, f32) {
    let sized = |line: &str| measure_line(line, family(font), weight, size).map(|(w, h)| (w as f32, h as f32));
    let (letter_w, line_h) = sized("M").unwrap_or((size, size * 1.33));
    let width = text.lines().filter_map(sized).map(|(w, _)| w).fold(0.0, f32::max);
    (if width > 0.0 { width } else { letter_w }, line_h * text.lines().count().max(1) as f32)
}

/// Tamaño de una fuente «Texto» con letra de `size` píxeles.
pub fn text_size(text: &str, size: f32) -> (f32, f32) {
    measure(text, CountdownFont::System, TEXT_WEIGHT, size)
}

fn weight(weight: CountdownWeight) -> i32 {
    match weight {
        CountdownWeight::Regular => 400,
        CountdownWeight::Semibold => 600,
        CountdownWeight::Bold => 700,
        CountdownWeight::Black => 900,
    }
}

fn countdown_padding(countdown: &Countdown) -> f32 {
    if countdown.style.background { countdown.style.bg_padding.clamp(0.0, 1000.0).round() } else { 0.0 }
}

/// Tamaño de la caja de una cuenta atrás: el de su texto más ancho (duración
/// completa o texto final), en píxeles de lienzo.
pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    let (style, pad) = (&countdown.style, countdown_padding(countdown));
    let sizes = countdown.layout_texts().into_iter().map(|text| measure(&text, style.font, weight(style.weight), style.size));
    let (w, h) = sizes.reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))?;
    Some((w + pad * 2.0, h + pad * 2.0))
}

impl Painter {
    pub fn line(&mut self, text: &str, font: CountdownFont, weight: i32, size: f32) -> Option<Arc<TextMask>> {
        let key = TextKey { text: text.to_string(), family: family(font), weight, size: size.round().max(4.0) as u32 };
        if let Some(cached) = self.texts.get(&key) {
            return cached.clone();
        }
        if self.texts.len() >= MAX_CACHED {
            self.texts.clear();
        }
        let mask = render_line(&key.text, key.family, key.weight, key.size as f32).map(Arc::new);
        self.texts.insert(key, mask.clone());
        mask
    }

    /// Como `line`, pero reduce la letra si no cabe en `max_w`.
    pub fn fitted(&mut self, text: &str, font: CountdownFont, weight: i32, size: f32, max_w: f32) -> Option<Arc<TextMask>> {
        let mask = self.line(text, font, weight, size)?;
        if mask.width as f32 <= max_w {
            return Some(mask);
        }
        self.line(text, font, weight, (size * max_w / mask.width as f32).floor())
    }

    /// Fuente «Texto»: cabe entera en su caja, sin deformarse.
    pub fn text_source(&mut self, out: &mut Surface, area: Area, text: &str, size: f32, rgb: u32) {
        let (_, scale) = contain((area.x, area.y, area.w, area.h), text_size(text, size));
        self.paragraph(out, area, text, CountdownFont::System, TEXT_WEIGHT, size * scale, rgb, false);
    }

    /// Cuenta atrás con `text` (el tiempo o el texto final) y su caja de fondo.
    pub fn countdown(&mut self, out: &mut Surface, area: Area, countdown: &Countdown, text: &str) {
        let Some(size) = countdown_size(countdown) else { return };
        let style = &countdown.style;
        // La escala sale del texto más ancho: no cambia de un segundo a otro.
        let (_, scale) = contain((area.x, area.y, area.w, area.h), size);
        if style.background {
            out.fill(area, area, style.bg_rgb, style.bg_opacity, style.bg_radius.max(0.0) * scale);
        }
        self.paragraph(out, area, text, style.font, weight(style.weight), style.size * scale, style.rgb, true);
    }

    /// Líneas centradas como bloque en `area`; cada una, a la izquierda del
    /// bloque o centrada en él.
    #[allow(clippy::too_many_arguments)]
    fn paragraph(
        &mut self, out: &mut Surface, area: Area, text: &str, font: CountdownFont, weight: i32, size: f32, rgb: u32, centered: bool,
    ) {
        let masks: Vec<_> = text.lines().map(|line| self.line(line, font, weight, size)).collect();
        let width = masks.iter().flatten().map(|m| m.width as f32).fold(0.0, f32::max);
        let Some(line_h) = masks.iter().flatten().map(|m| m.height as f32).next() else { return };
        // Sin recortar por la caja: al redondear, la letra puede pasarse un píxel.
        let clip = Area::new(0.0, 0.0, out.w as f32, out.h as f32);
        let left = area.x + (area.w - width) / 2.0;
        let mut y = area.y + (area.h - line_h * masks.len() as f32) / 2.0;
        for mask in masks {
            if let Some(mask) = mask {
                let x = if centered { left + (width - mask.width as f32) / 2.0 } else { left };
                out.text(&mask, x, y, clip, rgb, 1.0);
            }
            y += line_h;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (800, 300);

    /// Pinta sobre negro y devuelve el búfer y la caja de lo pintado `(x0, y0, x1, y1)`.
    fn paint(f: impl FnOnce(&mut Painter, &mut Surface)) -> (Vec<u8>, (u32, u32, u32, u32)) {
        let mut buf = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        f(&mut Painter::default(), &mut Surface { buf: &mut buf, w: SIZE.0 as i32, h: SIZE.1 as i32, opacity: 1.0 });
        let mut bounds = (u32::MAX, u32::MAX, 0, 0);
        for (i, px) in buf.chunks_exact(4).enumerate() {
            if px[..3] != [0, 0, 0] {
                let (x, y) = (i as u32 % SIZE.0, i as u32 / SIZE.0);
                bounds = (bounds.0.min(x), bounds.1.min(y), bounds.2.max(x), bounds.3.max(y));
            }
        }
        (buf, bounds)
    }

    #[test]
    fn text_keeps_case_and_accents_and_fits_its_box() {
        let area = Area::new(50.0, 50.0, 400.0, 120.0);
        let draw = |text: &'static str| paint(|p, out| p.text_source(out, area, text, 96.0, 0xFFFFFF));
        assert_ne!(draw("señal").0, draw("SEÑAL").0);
        assert_ne!(draw("canon").0, draw("cañón").0);
        for text in ["Hola", "Un texto bastante más largo que su caja", "Dos\nlíneas"] {
            let (x0, y0, x1, y1) = draw(text).1;
            assert!(x0 >= 48 && y0 >= 48 && x1 <= 452 && y1 <= 172, "{text}: {:?}", (x0, y0, x1, y1));
        }
        // Vacío o sólo espacios: nada, y sin fallar.
        assert_eq!(draw(" \n ").1.0, u32::MAX);
    }

    #[test]
    fn countdown_text_does_not_jump_between_seconds() {
        let countdown = Countdown::default();
        let (w, h) = countdown_size(&countdown).unwrap();
        let area = Area::new(20.0, 20.0, w, h);
        let mut plain = countdown.clone();
        plain.style.background = false;
        for font in CountdownFont::ALL {
            plain.style.font = font;
            let width = |text: &str| measure(text, font, 700, 80.0).0;
            assert_eq!(width("01:11"), width("08:88"), "{font:?}: cifras del mismo ancho");
        }
        let (x0, y0, x1, y1) = paint(|p, out| p.countdown(out, area, &countdown, "05:00")).1;
        assert!(x0 >= 20 && y0 >= 20 && x1 as f32 <= 21.0 + w && y1 as f32 <= 21.0 + h);
    }
}
