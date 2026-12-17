// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Texto con las fuentes del sistema: dibuja una línea con GDI y devuelve sólo
//! su cobertura (antialias en grises), para pintarla del color que haga falta.

use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::core::PCWSTR;

/// Cobertura (0–255) de una línea de texto, de arriba abajo y sin relleno.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextMask {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

/// Ancho máximo de una línea; lo que pase de ahí se corta.
const MAX_WIDTH: i32 = 32_000;

/// Dibuja `text` en una línea con la fuente `family` a `size` píxeles.
/// `weight` va de 100 a 900. `None` si no hay nada que dibujar o GDI falla.
pub fn render_line(text: &str, family: &str, weight: i32, size: f32) -> Option<TextMask> {
    with_line(text, family, weight, size, |dc, line| {
        // SAFETY: `with_line` da un contexto válido con la fuente seleccionada.
        unsafe { draw(dc, line) }
    })
}

/// Ancho y alto que ocupa `text` en una línea, sin dibujarlo.
pub fn measure_line(text: &str, family: &str, weight: i32, size: f32) -> Option<(u32, u32)> {
    with_line(text, family, weight, size, |dc, line| {
        let mut extent = SIZE::default();
        // SAFETY: como en `render_line`; `extent` es una variable local.
        let ok = unsafe { GetTextExtentPoint32W(dc, line, &mut extent) }.as_bool();
        (ok && extent.cx > 0 && extent.cy > 0).then_some((extent.cx.min(MAX_WIDTH) as u32, extent.cy as u32))
    })
}

/// Llama a `f` con un contexto de memoria que tiene la fuente seleccionada.
fn with_line<T>(text: &str, family: &str, weight: i32, size: f32, f: impl FnOnce(HDC, &[u16]) -> Option<T>) -> Option<T> {
    let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let utf16: Vec<u16> = line.encode_utf16().collect();
    let face: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let em = size.round().clamp(4.0, 1000.0) as i32;
    // SAFETY: `face` termina en cero y vive durante la llamada. Los objetos de
    // GDI se crean aquí, se deseleccionan y se liberan antes de salir.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let font = CreateFontW(
            -em, 0, 0, 0, weight.clamp(100, 900), 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY, 0, PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(dc, font.into());
        let result = f(dc, &utf16);
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        result
    }
}

/// # Safety
/// `dc` debe ser un contexto de memoria válido con la fuente ya seleccionada.
unsafe fn draw(dc: HDC, text: &[u16]) -> Option<TextMask> {
    // SAFETY: el contrato de la función; `bits` apunta a `width × height × 4`
    // bytes mientras exista el mapa de bits, y se copia antes de liberarlo.
    unsafe {
        let mut extent = SIZE::default();
        if !GetTextExtentPoint32W(dc, text, &mut extent).as_bool() || extent.cx <= 0 || extent.cy <= 0 {
            return None;
        }
        let (width, height) = (extent.cx.min(MAX_WIDTH), extent.cy);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negativo: filas de arriba abajo.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let mut mask = None;
        if !bits.is_null() {
            let old = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            let drawn = TextOutW(dc, 0, 0, text).as_bool();
            let _ = GdiFlush();
            if drawn {
                let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), width as usize * height as usize * 4);
                // Blanco sobre negro: cualquier canal es la cobertura.
                let alpha = pixels.chunks_exact(4).map(|px| px[1]).collect();
                mask = Some(TextMask { width: width as u32, height: height as u32, alpha });
            }
            SelectObject(dc, old);
        }
        let _ = DeleteObject(bitmap.into());
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_real_glyphs_with_antialiasing() {
        let mask = render_line("Iván Ñandú", "Segoe UI", 700, 48.0).expect("texto");
        assert_eq!(mask.alpha.len(), mask.width as usize * mask.height as usize);
        assert!(mask.alpha.contains(&255), "hay trazo macizo");
        assert!(mask.alpha.iter().any(|a| (1..255).contains(a)), "y bordes suaves");
    }

    #[test]
    fn accents_and_case_change_the_drawing() {
        let draw = |t: &str| render_line(t, "Segoe UI", 400, 40.0).expect("texto");
        assert_ne!(draw("n"), draw("ñ"));
        assert_ne!(draw("a"), draw("A"));
    }

    #[test]
    fn grows_with_the_size_and_ignores_blank_text() {
        let small = render_line("Hola", "Segoe UI", 400, 20.0).expect("texto");
        let big = render_line("Hola", "Segoe UI", 400, 40.0).expect("texto");
        assert!(big.width > small.width && big.height > small.height);
        assert_eq!(measure_line("Hola", "Segoe UI", 400, 40.0), Some((big.width, big.height)), "medir y dibujar coinciden");
        assert_eq!(render_line("  \n ", "Segoe UI", 400, 20.0), None);
    }
}
