use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    #[default]
    Restart,
    Resume,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndMode {
    #[default]
    Loop,
    HoldLastFrame,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoScene {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    /// Empty = no hotkey.
    #[serde(default)]
    pub hotkey: String,
    #[serde(default)]
    pub activation: ActivationMode,
    #[serde(default)]
    pub end_mode: EndMode,
    #[serde(skip)]
    pub position: Duration,
}

/// Owned by the engine thread: scene list, active scene, per-scene resume positions.
#[derive(Default)]
pub struct SceneManager {
    scenes: Vec<VideoScene>,
    pub active: Option<u64>,
}

impl SceneManager {
    /// Replace the list (UI edits) while keeping resume positions of scenes that still exist.
    pub fn set_scenes(&mut self, mut new: Vec<VideoScene>) {
        for s in &mut new {
            if let Some(old) = self.get(s.id) {
                s.position = old.position;
            }
        }
        self.scenes = new;
        if self.active.is_some_and(|id| self.get(id).is_none()) {
            self.active = None;
        }
    }

    pub fn get(&self, id: u64) -> Option<&VideoScene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    pub fn set_position(&mut self, id: u64, pos: Duration) {
        if let Some(s) = self.scenes.iter_mut().find(|s| s.id == id) {
            s.position = pos;
        }
    }

    /// Where playback starts when `id` is activated.
    pub fn start_position(&self, id: u64) -> Option<Duration> {
        self.get(id).map(|s| match s.activation {
            ActivationMode::Restart => Duration::ZERO,
            ActivationMode::Resume => s.position,
        })
    }

    /// Scene `step` places away from the active one, wrapping around.
    pub fn neighbor(&self, step: isize) -> Option<u64> {
        let n = self.scenes.len() as isize;
        if n == 0 {
            return None;
        }
        let idx = match self.active.and_then(|id| self.scenes.iter().position(|s| s.id == id)) {
            Some(i) => (i as isize + step).rem_euclid(n),
            None => 0,
        };
        Some(self.scenes[idx as usize].id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(id: u64, activation: ActivationMode) -> VideoScene {
        VideoScene {
            id,
            name: format!("s{id}"),
            path: PathBuf::new(),
            hotkey: String::new(),
            activation,
            end_mode: EndMode::Loop,
            position: Duration::ZERO,
        }
    }

    #[test]
    fn start_position_follows_activation_mode() {
        let mut m = SceneManager::default();
        m.set_scenes(vec![scene(1, ActivationMode::Restart), scene(2, ActivationMode::Resume)]);
        m.set_position(1, Duration::from_secs(5));
        m.set_position(2, Duration::from_secs(7));
        assert_eq!(m.start_position(1), Some(Duration::ZERO));
        assert_eq!(m.start_position(2), Some(Duration::from_secs(7)));
    }

    #[test]
    fn set_scenes_keeps_positions_and_clears_removed_active() {
        let mut m = SceneManager::default();
        m.set_scenes(vec![scene(1, ActivationMode::Resume), scene(2, ActivationMode::Resume)]);
        m.set_position(2, Duration::from_secs(3));
        m.active = Some(1);
        m.set_scenes(vec![scene(2, ActivationMode::Resume)]);
        assert_eq!(m.active, None);
        assert_eq!(m.start_position(2), Some(Duration::from_secs(3)));
    }

    #[test]
    fn neighbor_wraps() {
        let mut m = SceneManager::default();
        assert_eq!(m.neighbor(1), None);
        m.set_scenes(vec![scene(1, ActivationMode::Restart), scene(2, ActivationMode::Restart), scene(3, ActivationMode::Restart)]);
        assert_eq!(m.neighbor(1), Some(1)); // nothing active -> first
        m.active = Some(3);
        assert_eq!(m.neighbor(1), Some(1));
        m.active = Some(1);
        assert_eq!(m.neighbor(-1), Some(3));
    }
}
