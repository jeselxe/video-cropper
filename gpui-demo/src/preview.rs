use std::sync::Arc;
use std::time::{Duration, Instant};

/// A decoded preview frame in BGRA byte order, ready for the UI to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameRequest {
    pub(crate) seq: u64,
    pub(crate) path: String,
    pub(crate) time: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct FrameResult {
    pub(crate) seq: u64,
    pub(crate) time: f32,
    pub(crate) frame: Option<RawFrame>,
    pub(crate) error: Option<String>,
}

/// The decode side of the preview. Requests are cheap; results are polled.
pub(crate) trait FrameSource {
    fn request(&mut self, request: FrameRequest);
    fn poll(&mut self) -> Option<FrameResult>;
}

/// Monotonic time source. Injected so the engine can be tested without sleeps.
pub(crate) trait Clock {
    fn now(&self) -> Duration;
}

pub(crate) struct RealClock {
    start: Instant,
}

impl RealClock {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewState {
    Empty,
    Loading,
    Ready,
    Error(String),
}

pub(crate) struct PreviewUpdate {
    pub(crate) state: PreviewState,
    pub(crate) position: f32,
    pub(crate) frame: Option<Arc<RawFrame>>,
}

/// A decode that never answers must not leave the preview saying "Loading"
/// forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// UI-agnostic still-preview state machine.
///
/// The engine owns which frame should be on screen; the UI only converts the
/// frames it returns and asks it to seek or refresh.
pub(crate) struct PreviewEngine {
    clock: Box<dyn Clock>,
    source: Box<dyn FrameSource>,
    path: Option<String>,
    position: f32,
    seq: u64,
    applied_seq: u64,
    pending: bool,
    requested_at: Option<Duration>,
    state: PreviewState,
    frame: Option<Arc<RawFrame>>,
}

impl PreviewEngine {
    pub(crate) fn new(clock: Box<dyn Clock>, source: Box<dyn FrameSource>) -> Self {
        Self {
            clock,
            source,
            path: None,
            position: 0.0,
            seq: 0,
            applied_seq: 0,
            pending: false,
            requested_at: None,
            state: PreviewState::Empty,
            frame: None,
        }
    }

    pub(crate) fn load(&mut self, path: &str) {
        self.path = Some(path.to_string());
        self.position = 0.0;
        self.frame = None;
        self.issue_request();
    }

    pub(crate) fn seek(&mut self, time: f32) {
        if self.path.is_none() {
            return;
        }
        self.position = time.max(0.0);
        self.issue_request();
    }

    /// Force a new decode for the current position (the Pull Frame action).
    pub(crate) fn refresh(&mut self) {
        if self.path.is_none() {
            return;
        }
        self.issue_request();
    }

    fn issue_request(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.seq += 1;
        self.pending = true;
        self.requested_at = Some(self.clock.now());
        self.state = PreviewState::Loading;
        self.source.request(FrameRequest {
            seq: self.seq,
            path,
            time: self.position,
        });
    }

    pub(crate) fn tick(&mut self) -> PreviewUpdate {
        let mut delivered = None;
        while let Some(result) = self.source.poll() {
            if let Some(frame) = self.accept(result) {
                delivered = Some(frame);
            }
        }
        if self.pending {
            let expired = self
                .requested_at
                .map(|at| self.clock.now().saturating_sub(at) >= REQUEST_TIMEOUT)
                .unwrap_or(false);
            if expired {
                // Keep a late answer from landing after the timeout.
                self.applied_seq = self.seq;
                self.pending = false;
                self.requested_at = None;
                self.state = PreviewState::Error("Preview request timed out".into());
            }
        }
        PreviewUpdate {
            state: self.state.clone(),
            position: self.position,
            frame: delivered,
        }
    }

    fn accept(&mut self, result: FrameResult) -> Option<Arc<RawFrame>> {
        // Only the newest request owns the screen. Older results are already
        // stale, and a duplicate of the applied result is ignored as well.
        if result.seq != self.seq || result.seq <= self.applied_seq {
            return None;
        }
        self.applied_seq = result.seq;
        self.pending = false;
        self.requested_at = None;
        self.position = result.time.max(0.0);
        match (result.frame, result.error) {
            (Some(frame), _) => {
                let frame = Arc::new(frame);
                self.frame = Some(frame.clone());
                self.state = PreviewState::Ready;
                Some(frame)
            }
            (None, Some(error)) => {
                self.state = PreviewState::Error(error);
                None
            }
            (None, None) => {
                self.state = PreviewState::Error("No preview frame was returned".into());
                None
            }
        }
    }

    pub(crate) fn state(&self) -> &PreviewState {
        &self.state
    }

    #[cfg(test)]
    pub(crate) fn current_frame(&self) -> Option<&RawFrame> {
        self.frame.as_deref()
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Default)]
    struct ScriptedState {
        requests: Vec<FrameRequest>,
        results: VecDeque<FrameResult>,
    }

    struct ScriptedSource {
        shared: Arc<Mutex<ScriptedState>>,
    }

    impl FrameSource for ScriptedSource {
        fn request(&mut self, request: FrameRequest) {
            self.shared.lock().unwrap().requests.push(request);
        }

        fn poll(&mut self) -> Option<FrameResult> {
            self.shared.lock().unwrap().results.pop_front()
        }
    }

    struct ManualClock {
        now: Arc<Mutex<Duration>>,
    }

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            *self.now.lock().unwrap()
        }
    }

    fn engine() -> (
        PreviewEngine,
        Arc<Mutex<ScriptedState>>,
        Arc<Mutex<Duration>>,
    ) {
        let script = Arc::new(Mutex::new(ScriptedState::default()));
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let engine = PreviewEngine::new(
            Box::new(ManualClock { now: now.clone() }),
            Box::new(ScriptedSource {
                shared: script.clone(),
            }),
        );
        (engine, script, now)
    }

    fn requests(script: &Arc<Mutex<ScriptedState>>) -> Vec<FrameRequest> {
        script.lock().unwrap().requests.clone()
    }

    fn push(script: &Arc<Mutex<ScriptedState>>, result: FrameResult) {
        script.lock().unwrap().results.push_back(result);
    }

    fn frame_result(seq: u64, time: f32, tag: u8) -> FrameResult {
        FrameResult {
            seq,
            time,
            frame: Some(RawFrame {
                width: 1,
                height: 1,
                bgra: vec![tag, 0, 0, 255],
            }),
            error: None,
        }
    }

    fn error_result(seq: u64, time: f32, message: &str) -> FrameResult {
        FrameResult {
            seq,
            time,
            frame: None,
            error: Some(message.to_string()),
        }
    }

    fn tag(update: &PreviewUpdate) -> Option<u8> {
        update.frame.as_ref().map(|frame| frame.bgra[0])
    }

    #[test]
    fn empty_engine_reports_empty_state() {
        let (mut engine, _script, _now) = engine();

        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Empty);
        assert_eq!(update.position, 0.0);
        assert!(update.frame.is_none());
    }

    #[test]
    fn loading_a_source_requests_the_first_frame() {
        let (mut engine, script, _now) = engine();

        engine.load("match.mp4");

        let requests = requests(&script);
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0],
            FrameRequest {
                seq: 1,
                path: "match.mp4".into(),
                time: 0.0,
            }
        );
        assert_eq!(engine.state(), &PreviewState::Loading);
    }

    #[test]
    fn a_delivered_frame_becomes_the_current_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        assert_eq!(engine.tick().state, PreviewState::Loading);

        push(&script, frame_result(1, 0.0, 7));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(update.position, 0.0);
        assert_eq!(tag(&update), Some(7));
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(7));
    }

    #[test]
    fn seek_requests_the_new_position() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");

        engine.seek(12.5);

        let requests = requests(&script);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].seq, 2);
        assert_eq!(requests[1].time, 12.5);
        assert_eq!(engine.tick().position, 12.5);

        push(&script, frame_result(2, 12.5, 9));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(9));
        assert_eq!(update.position, 12.5);
    }

    #[test]
    fn a_superseded_result_is_ignored() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(1.0);
        engine.seek(2.0);

        push(&script, frame_result(2, 1.0, 2));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Loading);
        assert!(update.frame.is_none());
        assert_eq!(update.position, 2.0);
        assert!(engine.current_frame().is_none());

        push(&script, frame_result(3, 2.0, 3));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(3));
    }

    #[test]
    fn the_newest_requested_result_wins_when_several_are_ready() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(2.0);

        push(&script, frame_result(2, 2.0, 2));
        push(&script, frame_result(1, 0.0, 1));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(2));
        assert_eq!(update.position, 2.0);
    }

    #[test]
    fn refresh_reissues_the_request_for_the_same_position() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        push(&script, frame_result(1, 0.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.refresh();

        let requests = requests(&script);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].seq, 2);
        assert_eq!(requests[1].time, 0.0);

        push(&script, frame_result(2, 0.0, 4));
        assert_eq!(tag(&engine.tick()), Some(4));
    }

    #[test]
    fn a_failed_request_reports_an_error_and_keeps_the_last_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        push(&script, frame_result(1, 0.0, 5));
        assert_eq!(engine.tick().state, PreviewState::Ready);

        engine.seek(3.0);
        push(&script, error_result(2, 3.0, "decode failed"));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Error("decode failed".into()));
        assert!(update.frame.is_none());
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(5));
        assert_eq!(update.position, 3.0);
    }

    #[test]
    fn a_stalled_request_times_out() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");

        *now.lock().unwrap() = REQUEST_TIMEOUT + Duration::from_millis(1);
        let update = engine.tick();

        assert_eq!(
            update.state,
            PreviewState::Error("Preview request timed out".into())
        );
        assert!(!engine.is_pending());

        // A late answer for the abandoned request must not replace the error.
        push(&script, frame_result(1, 0.0, 3));
        let update = engine.tick();
        assert_eq!(
            update.state,
            PreviewState::Error("Preview request timed out".into())
        );
        assert!(update.frame.is_none());
    }

    #[test]
    fn loading_a_new_source_resets_the_frame_and_ignores_stale_results() {
        let (mut engine, script, _now) = engine();
        engine.load("first.mp4");
        push(&script, frame_result(1, 0.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.load("second.mp4");
        assert_eq!(engine.state(), &PreviewState::Loading);
        assert!(engine.current_frame().is_none());
        assert_eq!(engine.tick().position, 0.0);

        let requests = requests(&script);
        assert_eq!(requests.last().unwrap().path, "second.mp4");
        assert_eq!(requests.last().unwrap().time, 0.0);

        push(&script, frame_result(1, 0.0, 8));
        assert_eq!(engine.tick().state, PreviewState::Loading);

        push(&script, frame_result(2, 0.0, 6));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(6));
    }
}
