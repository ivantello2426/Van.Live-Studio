// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Nombre de la aplicación. Van.Live es un fork de Midulive: según NOTICE.md y
//! TRADEMARKS.md no puede llamarse «Midulive» ni usar su icono, y debe conservar
//! la atribución al proyecto original en la ventana «Acerca de».

use std::path::Path;

/// Nombre que ve el usuario.
pub const APP_NAME: &str = "Van.Live Studio";
/// Logo de la app dentro de los assets de la interfaz.
pub const LOGO_ASSET: &str = "vanlive/logo.png";
/// Nombre de las carpetas de datos (configuración, registros, grabaciones). Sigue siendo
/// «Van.Live» aunque la app se llame «Van.Live Studio»: así no se pierde la configuración.
pub const DATA_DIR: &str = "Van.Live";
/// Carpeta que usaba Midulive: se copia su configuración la primera vez.
pub const LEGACY_DATA_DIR: &str = "Midulive";
/// Proyecto original del que parte Van.Live.
pub const UPSTREAM_REPO: &str = "https://github.com/midudev/midulive";
/// Atribución obligatoria (NOTICE.md, término 1). No se traduce ni se quita.
pub const ATTRIBUTION: &str = "Based on Midulive by midudev (https://github.com/midudev/midulive)";

/// Si `new_dir` aún no existe y `old_dir` sí, copia sus archivos (sin
/// subcarpetas) para conservar la configuración de Midulive al pasar a Van.Live.
pub fn migrate_dir(old_dir: &Path, new_dir: &Path) {
    if new_dir.exists() || !old_dir.is_dir() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(new_dir) {
        log::warn!("No se pudo crear {}: {e}", new_dir.display());
        return;
    }
    let Ok(entries) = std::fs::read_dir(old_dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && let Err(e) = std::fs::copy(&path, new_dir.join(entry.file_name()))
        {
            log::warn!("No se pudo copiar {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migra_la_configuracion_de_midulive_una_vez() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join(LEGACY_DATA_DIR), root.path().join(DATA_DIR));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.json"), "{\"a\":1}").unwrap();
        migrate_dir(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("config.json")).unwrap(), "{\"a\":1}");
        // Ya migrada: no se pisa lo nuevo.
        std::fs::write(new.join("config.json"), "{\"b\":2}").unwrap();
        migrate_dir(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("config.json")).unwrap(), "{\"b\":2}");
    }

    #[test]
    fn no_se_llama_midulive() {
        assert_eq!(APP_NAME, "Van.Live Studio");
        // La carpeta de datos no cambia con el nombre: no se pierde la configuración.
        assert_eq!(DATA_DIR, "Van.Live");
        assert!(!APP_NAME.to_lowercase().contains("midulive"));
        assert!(ATTRIBUTION.contains("Based on Midulive by midudev"));
    }
}
