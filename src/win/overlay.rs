// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Logo sobre la imagen capturada.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Tamaño máximo del logo sobre un cuadro de 1280×720.
const MAX_SIZE: (u32, u32) = (220, 180);
const MARGIN: u32 = 24;

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub enum Corner {
    #[default]
    TopRight,
    BottomRight,
    BottomLeft,
    TopLeft,
}

impl Corner {
    pub fn next(self) -> Self {
        match self {
            Self::TopRight => Self::BottomRight,
            Self::BottomRight => Self::BottomLeft,
            Self::BottomLeft => Self::TopLeft,
            Self::TopLeft => Self::TopRight,
        }
    }
}

pub struct Logo {
    width: u32,
    height: u32,
    /// BGRA con alfa sin premultiplicar, como los cuadros capturados.
    pixels: Vec<u8>,
}

impl Logo {
    pub fn load(path: &Path) -> Result<Self, String> {
        let image = image::open(path).map_err(|error| error.to_string())?;
        // `thumbnail` conserva la proporción; las imágenes pequeñas no se amplían.
        let image = if image.width() > MAX_SIZE.0 || image.height() > MAX_SIZE.1 {
            image.thumbnail(MAX_SIZE.0, MAX_SIZE.1)
        } else {
            image
        };
        let mut pixels = image.to_rgba8();
        pixels.pixels_mut().for_each(|pixel| pixel.0.swap(0, 2));
        Ok(Self { width: pixels.width(), height: pixels.height(), pixels: pixels.into_raw() })
    }

    /// Mezcla el logo sobre `frame` (BGRA sin relleno), recortando lo que no quepa.
    pub fn draw(&self, frame: &mut [u8], (width, height): (u32, u32), corner: Corner) {
        let right = width.saturating_sub(self.width + MARGIN);
        let bottom = height.saturating_sub(self.height + MARGIN);
        let (left, top) = match corner {
            Corner::TopRight => (right, MARGIN),
            Corner::BottomRight => (right, bottom),
            Corner::BottomLeft => (MARGIN, bottom),
            Corner::TopLeft => (MARGIN, MARGIN),
        };
        for y in 0..self.height.min(height.saturating_sub(top)) {
            for x in 0..self.width.min(width.saturating_sub(left)) {
                let from = ((y * self.width + x) * 4) as usize;
                let to = (((top + y) * width + left + x) * 4) as usize;
                let alpha = u32::from(self.pixels[from + 3]);
                for channel in 0..3 {
                    let logo = u32::from(self.pixels[from + channel]);
                    let under = u32::from(frame[to + channel]);
                    frame[to + channel] = ((logo * alpha + under * (255 - alpha) + 127) / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_blends_a_png() {
        let file = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        // Un píxel rojo opaco y otro verde transparente.
        let mut image = image::RgbaImage::new(2, 1);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, image::Rgba([0, 255, 0, 0]));
        image.save(file.path()).unwrap();
        let logo = Logo::load(file.path()).unwrap();
        let size = (100, 60);
        let mut frame = vec![10; 100 * 60 * 4];
        logo.draw(&mut frame, size, Corner::TopLeft);
        let at = ((MARGIN * size.0 + MARGIN) * 4) as usize;
        assert_eq!(frame[at..at + 3], [0, 0, 255], "BGRA: rojo");
        assert_eq!(frame[at + 4..at + 7], [10, 10, 10], "transparente");
    }

    #[test]
    fn clips_when_the_frame_is_smaller_than_the_logo() {
        let logo = Logo { width: 50, height: 50, pixels: vec![255; 50 * 50 * 4] };
        let mut frame = vec![0; 8 * 8 * 4];
        for corner in [Corner::TopRight, Corner::BottomLeft] {
            logo.draw(&mut frame, (8, 8), corner);
        }
    }
}
