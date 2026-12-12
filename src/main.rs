// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Midulive: alternativa nativa a OBS. Todo el código `unsafe` (FFI con
//! los frameworks del sistema) vive en `crates/platform` (macOS) y `crates/win` (Windows).
#![forbid(unsafe_code)]
// En Windows, la versión release no abre una consola detrás de la ventana.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod brand;
#[macro_use]
mod i18n;
mod config;
mod engine;
mod logging;
#[cfg(target_os = "macos")]
mod obs_import;
#[cfg(target_os = "macos")]
mod selftest;
mod twitch;
mod youtube;
mod ui;

fn main() {
    #[cfg(target_os = "macos")]
    {
        // WebKit (fuentes de navegador) usa en este proceso su propio asignador, cuyo
        // hilo de limpieza suspende periódicamente todos los hilos (también los de
        // audio y composición) durante varios milisegundos. `Malloc=1` le indica que
        // use el del sistema; `libpas` lee la variable al cargarse (antes de `main`),
        // así que reejecutamos una sola vez con ella puesta.
        const KEY: &str = "Malloc";
        if std::env::var_os(KEY).is_none() && !cfg!(test) {
            relaunch_with_env(KEY, "1");
        }
    }

    let args: Vec<String> = std::env::args().collect();

    #[cfg(target_os = "macos")]
    {
        // `--import-obs` corre antes de abrir la ventana y escribe su propio informe.
        if args.iter().any(|a| a == "--import-obs") {
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let obs_dir = args
                .windows(2)
                .find(|w| w[0] == "--obs-dir")
                .map(|w| std::path::PathBuf::from(&w[1]));
            if let Err(e) = obs_import::run(obs_dir, dry_run) {
                eprintln!("Error: {e:#}");
                std::process::exit(1);
            }
            return;
        }
    }

    logging::init();
    log::info!("Van.Live Studio {} arrancando", env!("CARGO_PKG_VERSION"));

    #[cfg(target_os = "macos")]
    if args.iter().any(|a| a == "--selftest") {
        let code = selftest::run(&args);
        std::process::exit(code);
    }

    #[cfg(not(target_os = "macos"))]
    let _ = args;

    ui::run();
}

/// Reemplaza el proceso por el mismo ejecutable, con los mismos argumentos y
/// `key=value` en el entorno. Sólo vuelve si no se pudo (y se sigue sin ella).
#[cfg(target_os = "macos")]
fn relaunch_with_env(key: &str, value: &str) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(key, value)
        .exec();
}
