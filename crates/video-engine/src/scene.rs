use crate::compose::Transform;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    #[default]
    Restart,
    Resume,
    /// Keeps a logical clock running while inactive.
    Continuous,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndMode {
    #[default]
    Loop,
    HoldLastFrame,
    ReturnToDefault,
    NextScene,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    #[default]
    Instant,
    Crossfade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transition {
    #[serde(rename = "type")]
    pub kind: TransitionKind,
    pub duration_ms: u32,
}

impl Default for Transition {
    fn default() -> Self {
        Self { kind: TransitionKind::Instant, duration_ms: 300 }
    }
}

fn one() -> f32 {
    1.0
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
    #[serde(default)]
    pub transform: Transform,
    /// Playback rate, 0.25..=4.0.
    #[serde(default = "one")]
    pub speed: f32,
    #[serde(skip)]
    pub position: Duration,
    #[serde(skip)]
    pub left_at: Option<Instant>,
}

impl VideoScene {
    pub fn new(id: u64, name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            id,
            name: name.into(),
            path: path.into(),
            hotkey: String::new(),
            activation: ActivationMode::default(),
            end_mode: EndMode::default(),
            transform: Transform::default(),
            speed: 1.0,
            position: Duration::ZERO,
            left_at: None,
        }
    }
}

/// Where a scene starts when activated; resolved once the file's duration is known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StartSpec {
    pub base: Duration,
    /// Continuous mode: time keeps running from this instant.
    pub since: Option<Instant>,
    /// Wrap past the end (looping file) instead of clamping to the end.
    pub wrap: bool,
}

impl StartSpec {
    pub const ZERO: StartSpec = StartSpec { base: Duration::ZERO, since: None, wrap: false };

    pub fn at(pos: Duration) -> Self {
        Self { base: pos, ..Self::ZERO }
    }

    pub fn resolve(&self, now: Instant, duration: Duration) -> Duration {
        let t = self.base + self.since.map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
        if duration.is_zero() || t < duration {
            t // unknown duration: trust the position
        } else if self.wrap {
            Duration::from_nanos((t.as_nanos() % duration.as_nanos()) as u64)
        } else {
            duration
        }
    }
}

/// Owned by the engine thread: scene list, active scene, per-scene resume positions.
#[derive(Default)]
pub struct SceneManager {
    scenes: Vec<VideoScene>,
    pub active: Option<u64>,
    pub default_id: Option<u64>,
}

impl SceneManager {
    /// Replace the list (UI edits) while keeping playback state of scenes that still exist.
    pub fn set_scenes(&mut self, mut new: Vec<VideoScene>, default_id: Option<u64>) {
        for s in &mut new {
            if let Some(old) = self.get(s.id) {
                (s.position, s.left_at) = (old.position, old.left_at);
            }
        }
        self.scenes = new;
        self.default_id = default_id.filter(|&id| self.get(id).is_some());
        if self.active.is_some_and(|id| self.get(id).is_none()) {
            self.active = None;
        }
    }

    pub fn get(&self, id: u64) -> Option<&VideoScene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    pub fn active_scene(&self) -> Option<&VideoScene> {
        self.active.and_then(|id| self.get(id))
    }

    /// Record where the outgoing scene stopped.
    pub fn deactivate(&mut self, id: u64, pos: Duration, now: Instant) {
        if let Some(s) = self.scenes.iter_mut().find(|s| s.id == id) {
            (s.position, s.left_at) = (pos, Some(now));
        }
    }

    pub fn start_spec(&self, id: u64) -> Option<StartSpec> {
        self.get(id).map(|s| match s.activation {
            ActivationMode::Restart => StartSpec::ZERO,
            ActivationMode::Resume => StartSpec::at(s.position),
            ActivationMode::Continuous => StartSpec { base: s.position, since: s.left_at, wrap: s.end_mode == EndMode::Loop },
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
        VideoScene { activation, ..VideoScene::new(id, format!("s{id}"), "") }
    }

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn start_spec_follows_activation_mode() {
        let now = Instant::now();
        let mut m = SceneManager::default();
        m.set_scenes(vec![scene(1, ActivationMode::Restart), scene(2, ActivationMode::Resume), scene(3, ActivationMode::Continuous)], None);
        for id in 1..=3 {
            m.deactivate(id, S(5), now);
        }
        let later = now + S(3);
        let d = S(60);
        assert_eq!(m.start_spec(1).unwrap().resolve(later, d), S(0));
        assert_eq!(m.start_spec(2).unwrap().resolve(later, d), S(5));
        assert_eq!(m.start_spec(3).unwrap().resolve(later, d), S(8), "clock kept running for 3 s");
    }

    #[test]
    fn continuous_wraps_when_looping_and_clamps_when_holding() {
        let now = Instant::now();
        let looping = StartSpec { base: S(8), since: Some(now), wrap: true };
        assert_eq!(looping.resolve(now + S(5), S(10)), S(3));
        let holding = StartSpec { wrap: false, ..looping };
        assert_eq!(holding.resolve(now + S(5), S(10)), S(10));
        assert_eq!(StartSpec::ZERO.resolve(now, Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn set_scenes_keeps_state_and_validates_default() {
        let now = Instant::now();
        let mut m = SceneManager::default();
        m.set_scenes(vec![scene(1, ActivationMode::Resume), scene(2, ActivationMode::Resume)], Some(2));
        m.deactivate(2, S(3), now);
        m.active = Some(1);
        m.set_scenes(vec![scene(2, ActivationMode::Resume)], Some(1));
        assert_eq!(m.active, None);
        assert_eq!(m.default_id, None, "default pointing at a removed scene is dropped");
        assert_eq!(m.start_spec(2).unwrap().resolve(now, S(60)), S(3));
    }

    #[test]
    fn neighbor_wraps() {
        let mut m = SceneManager::default();
        assert_eq!(m.neighbor(1), None);
        m.set_scenes(vec![scene(1, ActivationMode::Restart), scene(2, ActivationMode::Restart), scene(3, ActivationMode::Restart)], None);
        assert_eq!(m.neighbor(1), Some(1)); // nothing active -> first
        m.active = Some(3);
        assert_eq!(m.neighbor(1), Some(1));
        m.active = Some(1);
        assert_eq!(m.neighbor(-1), Some(3));
    }
}
