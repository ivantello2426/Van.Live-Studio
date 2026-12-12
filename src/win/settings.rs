// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Ajustes que se recuerdan entre sesiones en Windows. La clave de emisión no
//! está entre ellos: nunca se escribe en disco.

use super::overlay::Corner;
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Nombre del destino elegido.
    pub destination: String,
    /// Servidor del destino RTMP propio.
    pub server: String,
    pub logo: Option<PathBuf>,
    pub corner: Corner,
    pub microphone: bool,
    pub system_audio: bool,
    pub microphone_volume: f32,
    pub system_volume: f32,
    /// Se muestra el lienzo vertical.
    pub show_vertical: bool,
    pub crop_vertical: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            destination: "Twitch".into(),
            server: String::new(),
            logo: None,
            corner: Corner::default(),
            microphone: true,
            system_audio: true,
            microphone_volume: 1.0,
            system_volume: 1.0,
            show_vertical: true,
            crop_vertical: true,
        }
    }
}

/// `%APPDATA%\Midulive\windows.json`.
pub fn path() -> Option<PathBuf> {
    // Las pruebas no tocan los ajustes de quien las ejecuta.
    if cfg!(test) {
        let dir = std::env::temp_dir().join(format!("midulive-test-{}", std::process::id()));
        return Some(dir.join("windows.json"));
    }
    Some(dirs::config_dir()?.join("Midulive").join("windows.json"))
}

impl Settings {
    /// Un archivo ausente o dañado deja los ajustes por defecto.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Escribe en un temporal y lo renombra: un corte no deja el archivo a medias.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("windows.json");
        assert_eq!(Settings::load(&path), Settings::default());
        let settings = Settings { corner: Corner::BottomLeft, microphone: false, ..Settings::default() };
        settings.save(&path).unwrap();
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        std::fs::write(&path, "no es json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }
}
