// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Tema, iconos y logos: los mismos que en macOS (`ui/mod.rs`).

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use std::borrow::Cow;

pub fn accent() -> Hsla {
    rgb(0x7C6CFF).into()
}
pub fn live() -> Hsla {
    rgb(0xFF3B4E).into()
}
pub fn ok() -> Hsla {
    rgb(0x34D399).into()
}
pub fn warn() -> Hsla {
    rgb(0xFBBF24).into()
}
pub fn panel() -> Hsla {
    rgb(0x15171C).into()
}
pub fn row_selected() -> Hsla {
    rgb(0x2A2550).into()
}
pub fn stage() -> Hsla {
    rgb(0x08090B).into()
}

pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        t.background = rgb(0x0E0F13).into();
        t.foreground = rgb(0xE6E8EE).into();
        t.border = rgb(0x24272F).into();
        t.input = rgb(0x2C303A).into();
        t.muted = rgb(0x1C1F26).into();
        t.muted_foreground = rgb(0x8B93A7).into();
        t.primary = accent();
        t.primary_hover = rgb(0x8F81FF).into();
        t.primary_active = rgb(0x6A5AF0).into();
        t.primary_foreground = rgb(0xFFFFFF).into();
        t.ring = accent();
        t.button_primary = accent();
        t.button_primary_hover = rgb(0x8F81FF).into();
        t.button_primary_active = rgb(0x6A5AF0).into();
        t.button_primary_foreground = rgb(0xFFFFFF).into();
        t.button_danger = live();
        t.button_danger_hover = rgb(0xFF5A6A).into();
        t.button_danger_active = rgb(0xE5303F).into();
        t.button_danger_foreground = rgb(0xFFFFFF).into();
        t.secondary = rgb(0x1F232B).into();
        t.secondary_hover = rgb(0x272C36).into();
        t.secondary_active = rgb(0x2E3440).into();
        t.title_bar = rgb(0x111318).into();
        t.title_bar_border = rgb(0x24272F).into();
        t.danger = live();
        t.slider_bar = accent();
        t.radius = px(6.);
        t.radius_lg = px(10.);
        t.font_size = px(13.);
    });
}

macro_rules! embedded {
    ($folder:literal, $($name:literal),*) => {
        &[$((concat!("midulive/", $folder, $name, ".svg"),
            include_bytes!(concat!("../../resources/", $folder, $name, ".svg")) as &[u8])),*]
    };
}

const ICONS: &[(&str, &[u8])] =
    embedded!("icons/", "monitor", "image", "radio", "record", "volume", "volume-off", "mic-off");
const LOGOS: &[(&str, &[u8])] = embedded!("platforms/", "youtube", "twitch", "kick", "x");

/// Recursos de gpui-kit más los iconos propios incrustados.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ICONS.iter().chain(LOGOS).find(|(name, _)| *name == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(*bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
