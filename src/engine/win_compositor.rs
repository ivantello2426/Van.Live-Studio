// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Compositor multicapa para Windows (lienzo Horizontal y Vertical):
//! pantallas, ventanas, imágenes/logos, texto, cuentas atrás, chat en pantalla
//! y transiciones entre escenas.

use super::devices::CapturedFrame;
use super::lower_third::Poses;
use super::text::{Area, Painter, Surface};
use crate::config::{
    Canvas, ChatHighlight, ChatMessage, Crop, Effects, Mask, Scene, SourceKind, TransitionKind, TwitchAlert,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub use super::text::{countdown_size, text_size};

#[derive(Clone)]
struct CachedImage {
    width: u32,
    height: u32,
    /// BGRA sin premultiplicar.
    pixels: Arc<Vec<u8>>,
}

pub struct WinCompositor {
    images: HashMap<String, Option<CachedImage>>,
    painter: Painter,
}

impl Default for WinCompositor {
    fn default() -> Self {
        Self { images: HashMap::new(), painter: Painter::default() }
    }
}

impl WinCompositor {
    fn load_image(&mut self, path: &str) -> Option<CachedImage> {
        if let Some(entry) = self.images.get(path) {
            return entry.clone();
        }
        let loaded = image::open(Path::new(path)).ok().map(|img| {
            let mut rgba = img.to_rgba8();
            rgba.pixels_mut().for_each(|p| p.0.swap(0, 2));
            CachedImage {
                width: rgba.width(),
                height: rgba.height(),
                pixels: Arc::new(rgba.into_raw()),
            }
        });
        self.images.insert(path.to_string(), loaded.clone());
        loaded
    }

    pub fn image_size(&mut self, path: &str) -> Option<(f32, f32)> {
        self.load_image(path).map(|img| (img.width as f32, img.height as f32))
    }

    /// Compone una escena sobre `buf` (BGRA `out_w × out_h`), reutilizando su memoria.
    /// Sin `poses`, los cintillos visibles salen enteros (sin animar su entrada).
    #[allow(clippy::too_many_arguments)]
    pub fn compose_into(
        &mut self,
        buf: &mut Vec<u8>,
        scene: &Scene,
        canvas: Canvas,
        canvas_size: (u32, u32),
        out_size: (u32, u32),
        captures: &HashMap<u64, CapturedFrame>,
        chat_messages: &[ChatMessage],
        chat_highlight: Option<&ChatHighlight>,
        twitch_alert: Option<&TwitchAlert>,
        poses: Option<&Poses>,
    ) -> Option<(f32, f32, f32, f32)> {
        let (out_w, out_h) = (out_size.0.max(2), out_size.1.max(2));
        let needed = out_w as usize * out_h as usize * 4;
        buf.resize(needed, 0);
        let sx = out_w as f32 / canvas_size.0.max(1) as f32;
        let sy = out_h as f32 / canvas_size.1.max(1) as f32;

        // Si la primera capa visible es una captura opaca que cubre todo el lienzo,
        // evitamos rellenar 8 MB de negro antes de sobreescribirla.
        let skip_clear = scene.sources.first().is_some_and(|s| {
            let l = s.layout(canvas);
            l.visible
                && s.opacity >= 0.999
                && s.effects.mask == Mask::None
                && s.effects.border_width <= 0.5
                && matches!(
                    s.kind,
                    SourceKind::Display { .. } | SourceKind::Window { .. } | SourceKind::Video { .. } | SourceKind::Camera { .. }
                )
                && captures.contains_key(&s.id)
                && (l.x * sx).round() <= 0.0
                && (l.y * sy).round() <= 0.0
                && ((l.x + l.w) * sx).round() >= out_w as f32
                && ((l.y + l.h) * sy).round() >= out_h as f32
        });
        if !skip_clear {
            buf.fill(0);
            for px in buf.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        let mut chat_rect = None;

        let since_epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let now_ms = since_epoch.as_millis() as u64;

        for source in &scene.sources {
            let layout = source.layout(canvas);
            // Un cintillo recién ocultado se sigue pintando mientras sale.
            let shown = match &source.kind {
                SourceKind::LowerThird(_) => poses.and_then(|p| p.get(source.id)),
                _ => None,
            }
            .unwrap_or(if layout.visible { 1.0 } else { 0.0 });
            if shown <= 0.0 || source.opacity <= 0.001 {
                continue;
            }
            let dst = RectPx {
                x: (layout.x * sx).round() as i32,
                y: (layout.y * sy).round() as i32,
                w: (layout.w * sx).round().max(1.0) as i32,
                h: (layout.h * sy).round().max(1.0) as i32,
            };

            let area = Area::new(layout.x * sx, layout.y * sy, layout.w * sx, layout.h * sy);

            match &source.kind {
                SourceKind::Display { .. } | SourceKind::Window { .. } | SourceKind::Video { .. } | SourceKind::Camera { .. } => {
                    if let Some(frame) = captures.get(&source.id) {
                        blit_bgra(
                            buf,
                            (out_w, out_h),
                            &frame.pixels,
                            (frame.width, frame.height),
                            dst,
                            layout.crop,
                            frame.source_size,
                            source.opacity,
                            &source.effects,
                            sx,
                            false,
                        );
                    } else if matches!(source.kind, SourceKind::Camera { .. }) {
                        // Sin señal todavía (abriendo, ocupada o desconectada): recuadro con el nombre.
                        fill_rounded_rect(buf, (out_w, out_h), dst, 0x1A1D26, 0.85 * source.opacity, (10.0 * sx) as i32);
                        draw_text_centered(buf, (out_w, out_h), dst, &source.name, 0x8B93A7, (1.5 * sx).max(1.0), source.opacity);
                    }
                }
                SourceKind::Image { path } => {
                    if let Some(img) = self.load_image(path) {
                        blit_bgra(
                            buf,
                            (out_w, out_h),
                            &img.pixels,
                            (img.width, img.height),
                            dst,
                            layout.crop,
                            (img.width, img.height),
                            source.opacity,
                            &source.effects,
                            sx,
                            true,
                        );
                    }
                }
                SourceKind::Color { rgb } => {
                    let rad = match source.effects.mask {
                        Mask::None => 0,
                        Mask::Rounded => (source.effects.radius * sx).round() as i32,
                        Mask::Circle => dst.w.min(dst.h) / 2,
                    };
                    fill_rounded_rect(buf, (out_w, out_h), dst, *rgb, source.opacity, rad);
                }
                SourceKind::Text { text, size, rgb, .. } => {
                    let mut out = Surface { buf, w: out_w as i32, h: out_h as i32, opacity: source.opacity };
                    self.painter.text_source(&mut out, area, text, *size, *rgb);
                }
                SourceKind::Countdown(c) => {
                    let mut out = Surface { buf, w: out_w as i32, h: out_h as i32, opacity: source.opacity };
                    self.painter.countdown(&mut out, area, c, &c.display_text(now_ms));
                }
                SourceKind::LowerThird(style) => {
                    self.painter.lower_third(buf, (out_w, out_h), area, style, shown, source.opacity, now_ms);
                }
                SourceKind::ChatFeed(feed) => {
                    if feed.bg_opacity > 0.01 {
                        fill_rounded_rect(
                            buf,
                            (out_w, out_h),
                            dst,
                            feed.bg_rgb,
                            feed.bg_opacity * source.opacity,
                            (feed.bg_radius * sx).round() as i32,
                        );
                    }
                    let scale = ((feed.size * sy) / 14.0).clamp(1.0, 4.0);
                    let line_h = (16.0 * scale) as i32 + (feed.gap * sy) as i32;
                    let pad = (12.0 * sx) as i32;
                    let mut y = dst.y + dst.h - pad - line_h;
                    let lines: Vec<(String, u32, String)> = if chat_messages.is_empty() {
                        vec![
                            ("ana_dev".into(), 0xFF8FB1, "Hola a todos!".into()),
                            ("carlos".into(), 0x7C6CFF, "Que buen directo!".into()),
                        ]
                    } else {
                        chat_messages
                            .iter()
                            .rev()
                            .take(12)
                            .map(|m| (m.content.name.clone(), m.content.color, m.content.text.clone()))
                            .collect()
                    };
                    for (name, color, text) in lines {
                        if y < dst.y + pad {
                            break;
                        }
                        let row = RectPx { x: dst.x + pad, y, w: (dst.w - pad * 2).max(1), h: line_h };
                        let full = format!("{name}: {text}");
                        draw_text_block(buf, (out_w, out_h), row, &full, color, scale, source.opacity);
                        y -= line_h;
                    }
                }
                SourceKind::Chat(style) => {
                    if let Some(hl) = chat_highlight {
                        chat_rect = Some((layout.x, layout.y, layout.w, layout.h));
                        fill_rounded_rect(
                            buf,
                            (out_w, out_h),
                            dst,
                            0x14161D,
                            0.92 * source.opacity,
                            (16.0 * sx) as i32,
                        );
                        let scale = ((style.size * sy) / 16.0).clamp(1.0, 6.0);
                        let pad = (18.0 * sx) as i32;
                        let title_rect = RectPx { x: dst.x + pad, y: dst.y + pad, w: (dst.w - pad * 2).max(1), h: dst.h };
                        draw_text_block(buf, (out_w, out_h), title_rect, &hl.name, hl.color, scale, source.opacity);
                        let body_rect = RectPx {
                            x: dst.x + pad,
                            y: dst.y + pad + (18.0 * scale) as i32,
                            w: (dst.w - pad * 2).max(1),
                            h: dst.h,
                        };
                        draw_text_block(buf, (out_w, out_h), body_rect, &hl.text, 0xFFFFFF, scale, source.opacity);
                    }
                }
                SourceKind::TwitchAlerts(style) => {
                    if let Some(alert) = twitch_alert {
                        fill_rounded_rect(
                            buf,
                            (out_w, out_h),
                            dst,
                            style.bg_rgb,
                            style.bg_opacity * source.opacity,
                            (16.0 * sx) as i32,
                        );
                        let scale = ((style.size * sy) / 14.0).clamp(1.0, 5.0);
                        let text = format!("{}: {}", alert.name, alert.title);
                        draw_text_centered(buf, (out_w, out_h), dst, &text, style.rgb, scale, source.opacity);
                    }
                }
                SourceKind::Browser(_) => {
                    fill_rounded_rect(buf, (out_w, out_h), dst, 0x1A1D26, 0.85 * source.opacity, (10.0 * sx) as i32);
                    draw_text_centered(buf, (out_w, out_h), dst, &source.name, 0x8B93A7, (1.5 * sx).max(1.0), source.opacity);
                }
            }
        }
        chat_rect
    }

    /// Mezcla dos cuadros BGRA del mismo tamaño según el tipo de transición (`t` en 0..1).
    pub fn blend_transition(kind: TransitionKind, from: &[u8], to: &[u8], t: f32) -> Vec<u8> {
        let t = t.clamp(0.0, 1.0);
        if from.len() != to.len() || kind == TransitionKind::Cut {
            return to.to_vec();
        }
        let mut out = vec![0u8; to.len()];
        match kind {
            TransitionKind::Cut => out.copy_from_slice(to),
            TransitionKind::Fade => {
                let b = (t * 256.0) as u32;
                let a = 256 - b;
                for (o, (f, n)) in out.chunks_exact_mut(4).zip(from.chunks_exact(4).zip(to.chunks_exact(4))) {
                    o[0] = ((u32::from(f[0]) * a + u32::from(n[0]) * b) >> 8) as u8;
                    o[1] = ((u32::from(f[1]) * a + u32::from(n[1]) * b) >> 8) as u8;
                    o[2] = ((u32::from(f[2]) * a + u32::from(n[2]) * b) >> 8) as u8;
                    o[3] = 255;
                }
            }
            TransitionKind::FadeToBlack => {
                let (src, k) = if t < 0.5 { (from, 1.0 - t * 2.0) } else { (to, (t - 0.5) * 2.0) };
                let scale = (k * 256.0) as u32;
                for (o, s) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    o[0] = ((u32::from(s[0]) * scale) >> 8) as u8;
                    o[1] = ((u32::from(s[1]) * scale) >> 8) as u8;
                    o[2] = ((u32::from(s[2]) * scale) >> 8) as u8;
                    o[3] = 255;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Countdown, Source};

    #[test]
    fn a_running_countdown_shows_the_time_left() {
        let size = (640, 360);
        let frame = |countdown: Countdown| {
            let mut scene = Scene::new("Prueba");
            scene.sources.push(Source::new("Cuenta", SourceKind::Countdown(countdown), size));
            let mut buf = Vec::new();
            WinCompositor::default().compose_into(&mut buf, &scene, Canvas::Main, size, size, &HashMap::new(), &[], None, None, None);
            buf
        };
        let stopped = Countdown { duration_secs: 600, ..Default::default() };
        let mut running = stopped.clone();
        running.start(crate::config::now_ms());
        assert!(frame(running) == frame(stopped), "recién iniciada marca la duración entera");
    }
}

#[derive(Clone, Copy)]
struct RectPx {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[allow(clippy::too_many_arguments)]
fn blit_bgra(
    dst: &mut [u8],
    (dst_w, dst_h): (u32, u32),
    src: &[u8],
    (src_w, src_h): (u32, u32),
    rect: RectPx,
    crop: Crop,
    native: (u32, u32),
    opacity: f32,
    effects: &Effects,
    scale_x: f32,
    has_alpha: bool,
) {
    if src_w == 0 || src_h == 0 || rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let nx = src_w as f32 / native.0.max(1) as f32;
    let ny = src_h as f32 / native.1.max(1) as f32;
    let c_left = (crop.left * nx).clamp(0.0, src_w as f32 - 1.0);
    let c_top = (crop.top * ny).clamp(0.0, src_h as f32 - 1.0);
    let c_right = (crop.right * nx).clamp(0.0, src_w as f32 - c_left - 1.0);
    let c_bottom = (crop.bottom * ny).clamp(0.0, src_h as f32 - c_top - 1.0);
    let eff_w = (src_w as f32 - c_left - c_right).max(1.0);
    let eff_h = (src_h as f32 - c_top - c_bottom).max(1.0);

    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = (rect.x + rect.w).min(dst_w as i32);
    let y1 = (rect.y + rect.h).min(dst_h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let op = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
    let radius = match effects.mask {
        Mask::None => 0.0,
        Mask::Rounded => (effects.radius * scale_x).min(rect.w.min(rect.h) as f32 * 0.5),
        Mask::Circle => rect.w.min(rect.h) as f32 * 0.5,
    };
    let border = (effects.border_width * scale_x).max(0.0);
    let b_col = rgb_to_bgr(effects.border_rgb);
    let half_w = rect.w as f32 * 0.5;
    let half_h = rect.h as f32 * 0.5;
    let cx = rect.x as f32 + half_w;
    let cy = rect.y as f32 + half_h;

    // Vía rápida 1:1 sin reescalado ni efectos: copia directa fila a fila (nitidez perfecta).
    let no_crop = c_left < 0.5 && c_top < 0.5 && c_right < 0.5 && c_bottom < 0.5;
    if no_crop && !has_alpha && op == 255 && radius <= 0.5 && border <= 0.5
        && rect.w == src_w as i32 && rect.h == src_h as i32
    {
        let copy_w = (x1 - x0) as usize * 4;
        let src_x0 = (x0 - rect.x) as usize * 4;
        for y in y0..y1 {
            let sy = (y - rect.y) as usize;
            let s_off = sy * src_w as usize * 4 + src_x0;
            let d_off = y as usize * dst_w as usize * 4 + x0 as usize * 4;
            dst[d_off..d_off + copy_w].copy_from_slice(&src[s_off..s_off + copy_w]);
        }
        return;
    }

    // Muestreo bilineal en punto fijo 16.16 (sin flotantes en el bucle interno).
    let max_sx = (src_w as usize).saturating_sub(1);
    let max_sy = (src_h as usize).saturating_sub(1);
    let src_stride = src_w as usize * 4;
    let step_x_fp = ((eff_w / rect.w as f32) * 65536.0).max(0.0) as usize;
    let step_y_fp = ((eff_h / rect.h as f32) * 65536.0).max(0.0) as usize;
    let base_x_fp = (c_left * 65536.0).max(0.0) as usize;
    let base_y_fp = (c_top * 65536.0).max(0.0) as usize;
    let max_sx_fp = max_sx << 16;
    let max_sy_fp = max_sy << 16;
    let check_shape = radius > 0.5 || border > 0.5;
    let opaque_fast = !check_shape && !has_alpha && op == 255;

    for y in y0..y1 {
        let sy_fp = (base_y_fp + (y - rect.y) as usize * step_y_fp).min(max_sy_fp);
        let sy0 = sy_fp >> 16;
        let sy1 = (sy0 + 1).min(max_sy);
        let fy = ((sy_fp & 0xFFFF) >> 8) as u32;
        let iy = 256 - fy;
        let row0 = sy0 * src_stride;
        let row1 = sy1 * src_stride;
        let dst_row = y as usize * dst_w as usize * 4;
        let mut sx_fp = base_x_fp + (x0 - rect.x) as usize * step_x_fp;

        if opaque_fast {
            for x in x0..x1 {
                let c_fp = sx_fp.min(max_sx_fp);
                let sx0 = c_fp >> 16;
                let sx1 = (sx0 + 1).min(max_sx);
                let fx = ((c_fp & 0xFFFF) >> 8) as u32;
                let ix = 256 - fx;

                let p00 = row0 + sx0 * 4;
                let p01 = row0 + sx1 * 4;
                let p10 = row1 + sx0 * 4;
                let p11 = row1 + sx1 * 4;
                let w00 = ix * iy;
                let w01 = fx * iy;
                let w10 = ix * fy;
                let w11 = fx * fy;

                let d_at = dst_row + x as usize * 4;
                dst[d_at] = ((u32::from(src[p00]) * w00 + u32::from(src[p01]) * w01 + u32::from(src[p10]) * w10 + u32::from(src[p11]) * w11 + 32768) >> 16) as u8;
                dst[d_at + 1] = ((u32::from(src[p00 + 1]) * w00 + u32::from(src[p01 + 1]) * w01 + u32::from(src[p10 + 1]) * w10 + u32::from(src[p11 + 1]) * w11 + 32768) >> 16) as u8;
                dst[d_at + 2] = ((u32::from(src[p00 + 2]) * w00 + u32::from(src[p01 + 2]) * w01 + u32::from(src[p10 + 2]) * w10 + u32::from(src[p11 + 2]) * w11 + 32768) >> 16) as u8;
                dst[d_at + 3] = 255;
                sx_fp += step_x_fp;
            }
            continue;
        }

        for x in x0..x1 {
            let mut on_border = false;
            if check_shape {
                let dx = (x as f32 + 0.5 - cx).abs();
                let dy = (y as f32 + 0.5 - cy).abs();
                let dist = rounded_box_sdf(dx, dy, half_w, half_h, radius);
                if dist > 0.0 {
                    sx_fp += step_x_fp;
                    continue;
                }
                if border > 0.5 && dist > -border {
                    on_border = true;
                }
            }
            let d_at = dst_row + x as usize * 4;
            if on_border {
                blend_pixel(&mut dst[d_at..d_at + 4], b_col[0], b_col[1], b_col[2], op);
                sx_fp += step_x_fp;
                continue;
            }
            let c_fp = sx_fp.min(max_sx_fp);
            let sx0 = c_fp >> 16;
            let sx1 = (sx0 + 1).min(max_sx);
            let fx = ((c_fp & 0xFFFF) >> 8) as u32;
            let ix = 256 - fx;

            let p00 = row0 + sx0 * 4;
            let p01 = row0 + sx1 * 4;
            let p10 = row1 + sx0 * 4;
            let p11 = row1 + sx1 * 4;

            let w00 = ix * iy;
            let w01 = fx * iy;
            let w10 = ix * fy;
            let w11 = fx * fy;

            let b = ((u32::from(src[p00]) * w00 + u32::from(src[p01]) * w01 + u32::from(src[p10]) * w10 + u32::from(src[p11]) * w11 + 32768) >> 16) as u8;
            let g = ((u32::from(src[p00 + 1]) * w00 + u32::from(src[p01 + 1]) * w01 + u32::from(src[p10 + 1]) * w10 + u32::from(src[p11 + 1]) * w11 + 32768) >> 16) as u8;
            let r = ((u32::from(src[p00 + 2]) * w00 + u32::from(src[p01 + 2]) * w01 + u32::from(src[p10 + 2]) * w10 + u32::from(src[p11 + 2]) * w11 + 32768) >> 16) as u8;
            let a = if has_alpha {
                let sa = (u32::from(src[p00 + 3]) * w00 + u32::from(src[p01 + 3]) * w01 + u32::from(src[p10 + 3]) * w10 + u32::from(src[p11 + 3]) * w11 + 32768) >> 16;
                (sa * op) / 255
            } else {
                op
            };

            if a == 255 {
                dst[d_at] = b;
                dst[d_at + 1] = g;
                dst[d_at + 2] = r;
                dst[d_at + 3] = 255;
            } else if a > 0 {
                blend_pixel(&mut dst[d_at..d_at + 4], b, g, r, a);
            }
            sx_fp += step_x_fp;
        }
    }
}

pub(super) fn rounded_box_sdf(dx: f32, dy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = dx - (hw - r);
    let qy = dy - (hh - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

pub(super) fn rgb_to_bgr(color: u32) -> [u8; 3] {
    [(color & 0xFF) as u8, ((color >> 8) & 0xFF) as u8, ((color >> 16) & 0xFF) as u8]
}

pub(super) fn blend_pixel(dst: &mut [u8], b: u8, g: u8, r: u8, alpha: u32) {
    let inv = 255 - alpha;
    dst[0] = ((u32::from(b) * alpha + u32::from(dst[0]) * inv + 127) / 255) as u8;
    dst[1] = ((u32::from(g) * alpha + u32::from(dst[1]) * inv + 127) / 255) as u8;
    dst[2] = ((u32::from(r) * alpha + u32::from(dst[2]) * inv + 127) / 255) as u8;
    dst[3] = 255;
}

fn fill_rounded_rect(buf: &mut [u8], (w, h): (u32, u32), rect: RectPx, color: u32, opacity: f32, radius: i32) {
    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = (rect.x + rect.w).min(w as i32);
    let y1 = (rect.y + rect.h).min(h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let a = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
    let [b, g, r] = rgb_to_bgr(color);
    let hw = rect.w as f32 * 0.5;
    let hh = rect.h as f32 * 0.5;
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let rad = (radius.max(0) as f32).min(hw.min(hh));
    for y in y0..y1 {
        let row = y as usize * w as usize * 4;
        for x in x0..x1 {
            if rad > 0.5 && rounded_box_sdf((x as f32 + 0.5 - cx).abs(), (y as f32 + 0.5 - cy).abs(), hw, hh, rad) > 0.0 {
                continue;
            }
            let at = row + x as usize * 4;
            blend_pixel(&mut buf[at..at + 4], b, g, r, a);
        }
    }
}

// ---------- Fuente bitmap compacta 5×7 para texto, cuentas atrás y chat ----------

fn draw_text_centered(buf: &mut [u8], size: (u32, u32), rect: RectPx, text: &str, color: u32, scale: f32, opacity: f32) {
    let s = scale.round().max(1.0) as i32;
    let char_w = 6 * s;
    let char_h = 8 * s;
    let text_w = text.chars().count() as i32 * char_w;
    let x = rect.x + (rect.w - text_w) / 2;
    let y = rect.y + (rect.h - char_h) / 2;
    draw_text_at(buf, size, x, y, rect.x + rect.w, rect.y + rect.h, text, color, s, opacity);
}

fn draw_text_block(buf: &mut [u8], size: (u32, u32), rect: RectPx, text: &str, color: u32, scale: f32, opacity: f32) {
    let s = scale.round().max(1.0) as i32;
    let line_h = 9 * s;
    let mut y = rect.y;
    for line in text.lines() {
        if y >= rect.y + rect.h {
            break;
        }
        draw_text_at(buf, size, rect.x, y, rect.x + rect.w, rect.y + rect.h, line, color, s, opacity);
        y += line_h;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_at(
    buf: &mut [u8],
    (w, h): (u32, u32),
    mut x: i32,
    y: i32,
    max_x: i32,
    max_y: i32,
    text: &str,
    color: u32,
    s: i32,
    opacity: f32,
) {
    let [b, g, r] = rgb_to_bgr(color);
    let a = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
    for ch in text.chars() {
        if x + 5 * s > max_x {
            break;
        }
        let glyph = glyph_5x7(ch);
        for (row_idx, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 == 0 {
                    continue;
                }
                for dy in 0..s {
                    let py = y + row_idx as i32 * s + dy;
                    if py < 0 || py >= h as i32 || py >= max_y {
                        continue;
                    }
                    let row_off = py as usize * w as usize * 4;
                    for dx in 0..s {
                        let px = x + col * s + dx;
                        if px < 0 || px >= w as i32 || px >= max_x {
                            continue;
                        }
                        let at = row_off + px as usize * 4;
                        blend_pixel(&mut buf[at..at + 4], b, g, r, a);
                    }
                }
            }
        }
        x += 6 * s;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' | 'Á' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' | 'É' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' | 'Í' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' | 'Ñ' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' | 'Ó' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' | 'Ú' | 'Ü' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        '!' | '¡' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' | '¿' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        ' ' => [0x00; 7],
        _ => [0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E, 0x00],
    }
}
