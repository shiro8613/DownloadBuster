use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Units {
    #[default]
    Si,
    Iec,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub effects: Effects,
    pub observer: Observer,
    pub app: App,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct App {
    pub autostart: bool,
    pub debug_logging: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub enabled: bool,
    pub units: Units,
    pub combo_timeout_ms: u64,
    pub text_lifetime_ms: u64,
    pub max_fps: u32,
    pub max_particles: usize,
    pub max_active_effects: usize,
    pub max_surfaces: usize,
    pub reduced_motion: bool,
    pub flash_enabled: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            enabled: true,
            units: Units::Si,
            combo_timeout_ms: 2200,
            text_lifetime_ms: 2200,
            max_fps: 60,
            max_particles: 4096,
            max_active_effects: 32,
            max_surfaces: 8,
            reduced_motion: false,
            flash_enabled: true,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Observer {
    pub batch_window_ms: u64,
    pub folder_scan_max_entries: usize,
    pub folder_scan_timeout_ms: u64,
    pub icon_cache_mib: usize,
    pub worker_threads: usize,
}

impl Default for Observer {
    fn default() -> Self {
        Self {
            batch_window_ms: 150,
            folder_scan_max_entries: 100000,
            folder_scan_timeout_ms: 2000,
            icon_cache_mib: 16,
            worker_threads: 2,
        }
    }
}

pub fn directory() -> PathBuf {
    PathBuf::from(
        std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| std::env::temp_dir().into_os_string()),
    )
    .join("DownloadBuster")
}

impl Config {
    fn validated(mut self) -> Self {
        let e = &mut self.effects;
        e.combo_timeout_ms = e.combo_timeout_ms.clamp(100, 30000);
        e.text_lifetime_ms = e.text_lifetime_ms.clamp(400, 10000);
        e.max_fps = e.max_fps.clamp(10, 144);
        e.max_particles = e.max_particles.clamp(16, 4096);
        e.max_active_effects = e.max_active_effects.clamp(1, 32);
        e.max_surfaces = e.max_surfaces.clamp(1, 8);
        let o = &mut self.observer;
        o.batch_window_ms = o.batch_window_ms.clamp(100, 200);
        o.folder_scan_max_entries = o.folder_scan_max_entries.clamp(1, 100000);
        o.folder_scan_timeout_ms = o.folder_scan_timeout_ms.clamp(50, 5000);
        o.icon_cache_mib = o.icon_cache_mib.clamp(1, 32);
        o.worker_threads = o.worker_threads.clamp(1, 4);
        self
    }

    pub fn load() -> Result<Self, String> {
        let path = directory().join("config.toml");
        match std::fs::read_to_string(path) {
            Ok(data) => toml::from_str::<Self>(&data)
                .map(Self::validated)
                .map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let c = Self::default();
                c.save().map_err(|e| e.to_string())?;
                Ok(c)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = directory();
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("config.tmp");
        std::fs::write(
            &tmp,
            toml::to_string_pretty(self).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(tmp, dir.join("config.toml"))
    }
}

#[test]
fn defaults_and_limits() {
    let example: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
    assert_eq!(
        toml::to_string(&example).unwrap(),
        toml::to_string(&Config::default()).unwrap()
    );
    let c: Config = toml::from_str("[effects]\nmax_fps=0").unwrap();
    assert_eq!(c.validated().effects.max_fps, 10);
    assert_eq!(Config::default().effects.combo_timeout_ms, 2200);
    assert_eq!(
        toml::from_str::<Config>("")
            .unwrap()
            .observer
            .folder_scan_max_entries,
        100000
    );
}
