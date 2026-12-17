use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};
use video_engine::{Mode, Transition, VideoScene};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GlobalKeys {
    pub next: String,
    pub previous: String,
    pub pause: String,
    pub restart: String,
    pub camera: String,
    pub reset_camera: String,
}

impl Default for GlobalKeys {
    fn default() -> Self {
        Self {
            next: "Ctrl+Alt+ArrowRight".into(),
            previous: "Ctrl+Alt+ArrowLeft".into(),
            pause: "Ctrl+Alt+P".into(),
            restart: "Ctrl+Alt+R".into(),
            camera: "Ctrl+Alt+S".into(),
            reset_camera: "Ctrl+Alt+D".into(),
        }
    }
}

/// Camera output format; only the combinations in `video_engine::MODES` are used.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CameraSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Position in the camera identity rotation, so a reset survives a restart.
    pub identity: u32,
}

impl Default for CameraSettings {
    fn default() -> Self {
        Self::from(Mode::DEFAULT)
    }
}

impl From<Mode> for CameraSettings {
    fn from(m: Mode) -> Self {
        Self { width: m.width, height: m.height, fps: m.fps, identity: 0 }
    }
}

impl CameraSettings {
    /// Unsupported combinations (hand-edited profile) fall back to the default.
    pub fn mode(&self) -> Mode {
        let m = Mode { width: self.width, height: self.height, fps: self.fps };
        if m.is_supported() { m } else { Mode::DEFAULT }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub schema_version: u32,
    pub default_scene_id: Option<u64>,
    pub scenes: Vec<VideoScene>,
    pub hotkeys: GlobalKeys,
    pub transition: Transition,
    pub camera: CameraSettings,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            default_scene_id: None,
            scenes: vec![],
            hotkeys: GlobalKeys::default(),
            transition: Transition::default(),
            camera: CameraSettings::default(),
        }
    }
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("RustVirtualCamera").join("profile.json")
}

/// Never fails: a broken profile is moved aside and defaults are used, with a warning for the UI.
pub fn load(path: &Path) -> (Profile, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Profile::default(), None),
        Err(e) => return (Profile::default(), Some(format!("Could not read {}: {e}", path.display()))),
    };
    match serde_json::from_str::<Profile>(&text) {
        Ok(p) if p.schema_version <= SCHEMA_VERSION => (p, None),
        Ok(p) => (Profile::default(), Some(keep_aside(path, &format!("schema {} is newer than this app", p.schema_version)))),
        Err(e) => (Profile::default(), Some(keep_aside(path, &e.to_string()))),
    }
}

/// Keep the unreadable file so autosave can't destroy the user's data.
fn keep_aside(path: &Path, why: &str) -> String {
    let bad = path.with_extension("invalid.json");
    let _ = std::fs::copy(path, &bad);
    format!("Profile ignored ({why}); original kept at {}", bad.display())
}

/// Atomic: write a temp file then rename over the old one.
pub fn save(path: &Path, p: &Profile) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(p)?)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rvc-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("profile.json")
    }

    #[test]
    fn roundtrip_and_spec_example_parses() {
        let path = tmp_path("roundtrip");
        // Shape from the spec's profile.json; old profiles
        // without transform/speed/transition fields must still load.
        let spec = r#"{"schema_version":1,"default_scene_id":1,"camera":{"fps":60},
            "transition":{"type":"crossfade","duration_ms":200},
            "scenes":[{"id":1,"name":"Intro","path":"C:/Videos/intro.mp4","hotkey":"F1","activation":"restart","end_mode":"loop"},
                      {"id":2,"name":"Two","path":"C:/v2.mp4","activation":"continuous","end_mode":"return_to_default",
                       "speed":2.0,"transform":{"mirror":true,"rotate":90,"fit":"fill"}}]}"#;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, spec).unwrap();
        let (p, warn) = load(&path);
        assert!(warn.is_none());
        assert_eq!(p.scenes.len(), 2);
        assert_eq!(p.scenes[1].end_mode, video_engine::EndMode::ReturnToDefault);
        assert_eq!(p.scenes[1].activation, video_engine::ActivationMode::Continuous);
        assert!(p.scenes[1].transform.mirror && p.scenes[1].transform.fit == video_engine::Fit::Fill);
        assert_eq!((p.scenes[0].speed, p.scenes[1].speed), (1.0, 2.0));
        assert_eq!(p.transition.kind, video_engine::TransitionKind::Crossfade);
        assert_eq!(p.camera.mode(), Mode { width: 1280, height: 720, fps: 60 }, "missing fields keep defaults");
        assert_eq!(CameraSettings { width: 640, height: 480, fps: 30, identity: 0 }.mode(), Mode { width: 640, height: 480, fps: 30 });
        assert_eq!(CameraSettings { width: 800, height: 600, fps: 30, identity: 0 }.mode(), Mode::DEFAULT);

        save(&path, &p).unwrap();
        let (p2, _) = load(&path);
        assert_eq!(p2.default_scene_id, Some(1));
        assert_eq!(p2.scenes[0].hotkey, "F1");
    }

    #[test]
    fn invalid_profile_is_kept_aside() {
        let path = tmp_path("invalid");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        let (p, warn) = load(&path);
        assert!(p.scenes.is_empty());
        assert!(warn.is_some());
        assert!(path.with_extension("invalid.json").exists());
    }
}
