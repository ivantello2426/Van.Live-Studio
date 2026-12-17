// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa segura sobre las APIs de Windows que usa Midulive. Como `platform` en
//! macOS, reúne el `unsafe` para que la aplicación pueda prohibirlo.
// Fuera de Windows el crate queda vacío.
#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod aac;
pub mod camera;
pub mod h264;
pub mod video;
pub mod sys;
pub mod text;
