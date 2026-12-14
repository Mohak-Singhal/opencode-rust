//! [`StreamDriver`]: framing, protocol parsing and the terminal-event rule over one byte stream.

use crate::error::{AIError, HttpContext};
use crate::protocols::{StreamParser, route_label};
use crate::route::framing::{Frame, Framer};
use crate::types::{LLMEvent, LLMRequest};

/// Drives framing + parsing + the terminal rule over a byte stream.
pub struct StreamDriver {
    framer: Framer,
    parser: Box<dyn StreamParser>,
    label: String,
    stopped: bool,
    terminal_emitted: bool,
    halted: bool,
    pub http: Option<HttpContext>,
}

impl StreamDriver {
    pub fn new(request: &LLMRequest) -> Self {
        Self {
            framer: Framer::new(&request.model.route.framing),
            parser: request.model.route.protocol.parser(request),
            label: route_label(request),
            stopped: false,
            terminal_emitted: false,
            halted: false,
            http: None,
        }
    }

    /// True once a terminal frame was consumed (no more bytes are needed).
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    fn check(&mut self, events: Vec<LLMEvent>, out: &mut Vec<LLMEvent>) -> Result<(), AIError> {
        for event in events {
            if self.terminal_emitted {
                return Err(AIError::invalid_output(
                    &self.label,
                    format!(
                        "Provider emitted {} after the terminal event",
                        event.type_name()
                    ),
                )
                .with_http(self.http.clone()));
            }
            if event.is_terminal() {
                self.terminal_emitted = true;
            }
            out.push(event);
        }
        Ok(())
    }

    fn handle_frames(
        &mut self,
        frames: Vec<Frame>,
        out: &mut Vec<LLMEvent>,
    ) -> Result<(), AIError> {
        for frame in frames {
            if self.stopped {
                break;
            }
            let step = self.parser.step(&frame).map_err(|mut e| {
                // Keep a body the parser assembled; replace a missing one, or one that is just the event
                // re-serialized, with the frame as it came over the wire (`route/client.ts` `frameError`).
                let reserialized = match (&frame, &e.body) {
                    (Frame::Text(text), Some(body)) => {
                        serde_json::from_str::<serde_json::Value>(text)
                            .is_ok_and(|event| crate::json::encode(&event) == *body)
                    }
                    _ => false,
                };
                if e.body.is_none() || reserialized {
                    e.body = Some(frame.raw());
                }
                e.with_http(self.http.clone())
            })?;
            self.check(step.events, out)?;
            if step.terminal {
                self.stopped = true;
            }
        }
        Ok(())
    }

    /// The transport starts another request for the same response: the parser keeps its state
    /// (`NextRequest`), the next response body gets a fresh framer.
    pub fn next_request(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        let mut out = vec![];
        let events = self
            .parser
            .next_request()
            .map_err(|e| e.with_http(self.http.clone()))?;
        self.check(events, &mut out)?;
        Ok(out)
    }

    /// Feed one already-framed frame (WebSocket text frames).
    pub fn push_frame(&mut self, frame: Frame) -> Result<Vec<LLMEvent>, AIError> {
        let mut out = vec![];
        if self.stopped {
            return Ok(out);
        }
        self.handle_frames(vec![frame], &mut out)?;
        Ok(out)
    }

    /// Feed raw response bytes. On a failure the events decoded before it are lost; streaming callers use
    /// [`StreamDriver::push_events`].
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<LLMEvent>, AIError> {
        match self.push_events(bytes) {
            (events, None) => Ok(events),
            (_, Some(e)) => Err(e),
        }
    }

    /// Feed raw response bytes: the events of every frame decoded before a failure, then the failure. One read
    /// can carry several frames, and upstream's stream emits each frame's events before a later frame fails
    /// (e.g. text followed by an unknown `finish_reason` or an `error` event), so they must not be dropped.
    pub fn push_events(&mut self, bytes: &[u8]) -> (Vec<LLMEvent>, Option<AIError>) {
        let mut out = vec![];
        if self.stopped {
            return (out, None);
        }
        let frames = match self.framer.push(bytes) {
            Ok(frames) => frames,
            Err(e) => return (out, Some(e.with_http(self.http.clone()))),
        };
        let failure = self.handle_frames(frames, &mut out).err();
        (out, failure)
    }

    /// End of byte stream: flush framing, `onHalt`, then enforce the terminal rule.
    pub fn finish(&mut self) -> Result<Vec<LLMEvent>, AIError> {
        match self.finish_events() {
            (events, None) => Ok(events),
            (_, Some(e)) => Err(e),
        }
    }

    /// [`StreamDriver::finish`] keeping the events decoded before a failure (see [`StreamDriver::push_events`]).
    pub fn finish_events(&mut self) -> (Vec<LLMEvent>, Option<AIError>) {
        let mut out = vec![];
        if self.halted {
            return (out, None);
        }
        self.halted = true;
        if !self.stopped {
            let frames = match self.framer.finish() {
                Ok(frames) => frames,
                Err(e) => return (out, Some(e.with_http(self.http.clone()))),
            };
            if let Err(e) = self.handle_frames(frames, &mut out) {
                return (out, Some(e));
            }
        }
        let halt = match self.parser.on_halt() {
            Ok(halt) => halt,
            Err(e) => return (out, Some(e.with_http(self.http.clone()))),
        };
        if let Err(e) = self.check(halt, &mut out) {
            return (out, Some(e));
        }
        if !self.terminal_emitted {
            let e = AIError::incomplete_stream(
                &self.label,
                "The provider response ended unexpectedly.",
            )
            .with_http(self.http.clone());
            return (out, Some(e));
        }
        (out, None)
    }

    /// Decode a complete body (tests, recorded fixtures): every event up to the first error, then the error.
    pub fn decode_all(request: &LLMRequest, body: &[u8]) -> Vec<Result<LLMEvent, AIError>> {
        let mut driver = StreamDriver::new(request);
        let (events, failure) = driver.push_events(body);
        let mut out: Vec<Result<LLMEvent, AIError>> = events.into_iter().map(Ok).collect();
        if let Some(e) = failure {
            out.push(Err(e));
            return out;
        }
        let (events, failure) = driver.finish_events();
        out.extend(events.into_iter().map(Ok));
        out.extend(failure.map(Err));
        out
    }
}
