//! System-wide hotkeys. Events go straight to the engine from a listener thread,
//! so they work while the window is minimized and not repainting.

use crossbeam_channel::Sender;
use global_hotkey::{Error, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use video_engine::EngineCommand;

pub struct Binding {
    pub label: String,
    pub keys: String,
    pub cmd: EngineCommand,
}

pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    map: Arc<Mutex<HashMap<u32, EngineCommand>>>,
}

impl Hotkeys {
    /// Must be created on the UI thread (its hidden window is pumped by the UI event loop).
    pub fn new(engine: Sender<EngineCommand>) -> Result<Self, Error> {
        let manager = GlobalHotKeyManager::new()?;
        let map: Arc<Mutex<HashMap<u32, EngineCommand>>> = Default::default();
        let m = map.clone();
        let rx = GlobalHotKeyEvent::receiver().clone();
        std::thread::spawn(move || {
            while let Ok(ev) = rx.recv() {
                // Only the press: holding a key must not retrigger.
                if ev.state == HotKeyState::Pressed
                    && let Some(cmd) = m.lock().unwrap().get(&ev.id).cloned()
                    && engine.send(cmd).is_err()
                {
                    return;
                }
            }
        });
        Ok(Self { manager, registered: vec![], map })
    }

    /// Re-register everything. Returns one message per binding that failed.
    pub fn apply(&mut self, bindings: &[Binding]) -> Vec<String> {
        let _ = self.manager.unregister_all(&self.registered);
        self.registered.clear();
        let mut map = HashMap::new();
        let mut owner: HashMap<u32, &str> = HashMap::new();
        let mut errors = vec![];
        for b in bindings.iter().filter(|b| !b.keys.trim().is_empty()) {
            let hk = match parse(&b.keys) {
                Ok(hk) => hk,
                Err(e) => {
                    errors.push(format!("{}: '{}' is not a valid shortcut ({e})", b.label, b.keys));
                    continue;
                }
            };
            if let Some(other) = owner.get(&hk.id()) {
                errors.push(format!("{}: '{}' is already used by {other}", b.label, b.keys));
                continue;
            }
            match self.manager.register(hk) {
                Ok(()) => {
                    owner.insert(hk.id(), &b.label);
                    map.insert(hk.id(), b.cmd.clone());
                    self.registered.push(hk);
                }
                Err(Error::AlreadyRegistered(_)) => {
                    errors.push(format!("{}: '{}' is taken by Windows or another app", b.label, b.keys))
                }
                Err(e) => errors.push(format!("{}: '{}' could not be registered ({e})", b.label, b.keys)),
            }
        }
        *self.map.lock().unwrap() = map;
        errors
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        let _ = self.manager.unregister_all(&self.registered);
    }
}

pub fn parse(keys: &str) -> Result<HotKey, global_hotkey::hotkey::HotKeyParseError> {
    keys.trim().parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_shortcuts() {
        for k in ["F1", "Ctrl+Alt+1", "Ctrl+Alt+ArrowRight", "Ctrl+Alt+P", "ctrl+alt+r"] {
            assert!(parse(k).is_ok(), "{k}");
        }
        assert!(parse("Ctrl+Nope").is_err());
        assert_eq!(parse("Ctrl+Alt+P").unwrap().id(), parse("alt+ctrl+p").unwrap().id());
    }
}
