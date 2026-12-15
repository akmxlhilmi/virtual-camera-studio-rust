//! Background scene loading: open, seek and decode up to the start position off the output
//! thread, so switches never stall the camera cadence. Activation requests jump the queue
//! ahead of preloads.

use crate::{
    decoder::{self, Decoder, Frame},
    scene::StartSpec,
};
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use std::{path::PathBuf, time::{Duration, Instant}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The user is waiting: switch as soon as it is ready.
    Activate,
    /// Reopen the active scene after a decode error.
    Recover,
    /// Warm the cache for a likely next scene.
    Preload,
}

pub struct Request {
    pub id: u64,
    pub path: PathBuf,
    pub start: StartSpec,
    pub purpose: Purpose,
    pub token: u64,
}

/// A decoder positioned at `start`, with the frame to show and the next one already decoded.
pub struct Prepared {
    pub decoder: Decoder,
    pub first: Frame,
    pub pending: Option<Frame>,
    pub start: Duration,
}

pub struct Loaded {
    pub id: u64,
    pub path: PathBuf,
    pub purpose: Purpose,
    pub token: u64,
    pub result: Result<Prepared, String>,
}

pub struct Loader {
    urgent: Sender<Request>,
    background: Sender<Request>,
    pub done: Receiver<Loaded>,
}

impl Loader {
    pub fn spawn() -> Self {
        let (urgent, urgent_rx) = unbounded::<Request>();
        let (background, background_rx) = unbounded::<Request>();
        let (done_tx, done) = unbounded();
        std::thread::Builder::new()
            .name("scene-loader".into())
            .spawn(move || {
                let _ = decoder::init_thread();
                loop {
                    // Urgent first, then whichever arrives.
                    let req = match urgent_rx.try_recv() {
                        Ok(r) => r,
                        Err(_) => select! {
                            recv(urgent_rx) -> r => match r { Ok(r) => r, Err(_) => return },
                            recv(background_rx) -> r => match r { Ok(r) => r, Err(_) => return },
                        },
                    };
                    let result = prepare(&req.path, req.start);
                    let msg = Loaded { id: req.id, path: req.path, purpose: req.purpose, token: req.token, result };
                    if done_tx.send(msg).is_err() {
                        return;
                    }
                }
            })
            .expect("spawn loader thread");
        Self { urgent, background, done }
    }

    pub fn request(&self, req: Request) {
        let ch = if req.purpose == Purpose::Preload { &self.background } else { &self.urgent };
        let _ = ch.send(req);
    }
}

pub fn prepare(path: &std::path::Path, start: StartSpec) -> Result<Prepared, String> {
    let mut d = Decoder::open(path).map_err(|e| e.message().to_string())?;
    let start = start.resolve(Instant::now(), d.duration);
    if !start.is_zero() {
        d.seek(start).map_err(|e| format!("seek: {}", e.message()))?;
    }
    // Seeking lands on a keyframe at or before `start`; decode forward to it.
    let mut first = d.read_frame().map_err(|e| e.message().to_string())?.ok_or("no decodable frames")?;
    loop {
        match d.read_frame().map_err(|e| e.message().to_string())? {
            Some(f) if f.pts <= start => first = f,
            next => return Ok(Prepared { decoder: d, first, pending: next, start }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test_clip.mp4")
    }

    #[test]
    fn prepares_at_start_position() {
        decoder::init_thread().unwrap();
        let p = prepare(&clip(), StartSpec::at(Duration::from_millis(1000))).unwrap();
        assert!(p.first.pts <= Duration::from_millis(1000));
        assert!(p.first.pts > Duration::from_millis(900), "decoded forward from the keyframe: {:?}", p.first.pts);
        assert!(p.pending.unwrap().pts > Duration::from_millis(1000));
    }

    #[test]
    fn loader_reports_errors_and_results() {
        let l = Loader::spawn();
        l.request(Request { id: 1, path: "Z:/missing.mp4".into(), start: StartSpec::ZERO, purpose: Purpose::Preload, token: 1 });
        l.request(Request { id: 2, path: clip(), start: StartSpec::ZERO, purpose: Purpose::Activate, token: 2 });
        let mut got: Vec<_> = (0..2).map(|_| l.done.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        got.sort_by_key(|m| m.id);
        assert!(got[0].result.is_err());
        // The clip's first frame is at 66 ms (encoder start offset).
        assert!(got[1].result.as_ref().unwrap().first.pts < Duration::from_millis(100));
    }
}
