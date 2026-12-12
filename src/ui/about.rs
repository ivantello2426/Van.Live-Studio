//! Ventana «Acerca de Van.Live»: versión, copyright, licencia y enlaces.
//!
//! Son los avisos legales que pide la GPL-3.0 a una app con interfaz (sección 0,
//! «Appropriate Legal Notices»): el copyright, que no hay garantía, que se puede
//! redistribuir con esa licencia y cómo leerla. Van.Live es un fork de Midulive:
//! aquí va también la atribución que exige el término 1 de `NOTICE.md`.

use crate::brand::{APP_NAME, ATTRIBUTION, UPSTREAM_REPO};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, |dialog, _, cx| dialog.w(px(480.)).child(body(cx)));
}

fn body(cx: &App) -> Div {
    let theme = cx.theme();
    let link = |id: &'static str, label: &'static str, url: String| {
        Button::new(id).xsmall().ghost().icon(IconName::ExternalLink).label(label).on_click(move |_, _, cx| cx.open_url(&url))
    };
    v_flex()
        .gap_3()
        .items_center()
        .text_center()
        .pb_2()
        .child(
            v_flex()
                .items_center()
                .gap_1()
                .child(img(crate::brand::LOGO_ASSET).size(px(64.)))
                .child(div().text_lg().font_semibold().child(APP_NAME))
                .child(div().text_sm().text_color(theme.muted_foreground).child(trf!(
                    "Versión {}",
                    "Version {}",
                    env!("CARGO_PKG_VERSION")
                ))),
        )
        // Atribución obligatoria al proyecto original (NOTICE.md, término 1).
        .child(
            v_flex()
                .debug_selector(|| "about-attribution".into())
                .gap_1()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .child(div().text_sm().font_semibold().child(ATTRIBUTION))
                .child(div().text_xs().text_color(theme.muted_foreground).child(tr(
                    "Van.Live Studio es un fork de Midulive, creado por Miguel Ángel Durán (midudev). \
                     No es la versión oficial de Midulive ni está respaldado por su autor.",
                    "Van.Live Studio is a fork of Midulive, created by Miguel Ángel Durán (midudev). \
                     It is not the official Midulive and is not endorsed by its author.",
                ))),
        )
        .child(div().text_sm().child("Copyright © 2026 Miguel Ángel Durán (midudev)"))
        .child(div().text_xs().text_color(theme.muted_foreground).child(tr(
            "Software libre: puedes redistribuirlo y modificarlo según la GNU General Public License versión 3, \
             con los términos adicionales de atribución y marca de NOTICE.md. Se ofrece SIN NINGUNA GARANTÍA.",
            "Free software: you can redistribute and modify it under the GNU General Public License version 3, \
             with the additional attribution and trademark terms in NOTICE.md. It comes with ABSOLUTELY NO WARRANTY.",
        )))
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .justify_center()
                .child(link("about-source", tr("Midulive original", "Original Midulive"), UPSTREAM_REPO.into()))
                .child(link("about-license", tr("Licencia", "License"), format!("{UPSTREAM_REPO}/blob/main/LICENSE")))
                .child(link(
                    "about-notice",
                    tr("Términos adicionales", "Additional terms"),
                    format!("{UPSTREAM_REPO}/blob/main/NOTICE.md"),
                ))
                .child(link(
                    "about-third-party",
                    tr("Licencias de terceros", "Third-party licenses"),
                    format!("{UPSTREAM_REPO}/blob/main/THIRD_PARTY_LICENSES.md"),
                )),
        )
}
