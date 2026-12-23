use smithay::{
    backend::{input::InputEvent, libinput::LibinputInputBackend},
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        input::{
            Device, DeviceCapability, Event as LibinputEvent, Libinput,
            event::{DeviceEvent, EventTrait},
        },
    },
};

use crate::input::{PointerDevices, PointerMotionKind, pointer_motion_kind};
use crate::state::DriftWm;

/// Passes per `process_events` call: the drain, plus one for what handling it
/// queued.
const MAX_PASSES: usize = 2;

/// Hands over each libinput drain whole, so a consumer sees a device's removal
/// behind the releases libinput posts as it lets go of the device. The inner
/// source must answer `PostAction::Continue` (a pass that found events drops its
/// answer) and act on its own token whatever the readiness, since a resumed turn
/// carries none.
///
/// The inner source's own `before_sleep`, which dispatches whatever libinput
/// queued without making its fd readable, is not forwarded. What handling a
/// batch queues is taken by the second pass, and a call that used up its passes
/// is resumed by this wrapper's `before_sleep`; what is queued outside a batch
/// (a session suspend or resume, a send-events change from a config reload or
/// the trackpad toggle) waits for the fd's next activity.
pub(super) struct LibinputBatches<S> {
    pub(super) source: S,
    /// Set when a call used up its passes, for `before_sleep` to resume it.
    pub(super) resume: Option<Token>,
}

impl<S: EventSource<Ret = ()>> EventSource for LibinputBatches<S> {
    type Event = Vec<S::Event>;
    type Metadata = ();
    type Ret = ();
    type Error = S::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, S::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        // Handling a batch can queue events (a send-events toggle) that no fd
        // readiness announces, so a non-empty pass is followed by another. The
        // cap keeps a chatty device from starving rendering and clients.
        for _ in 0..MAX_PASSES {
            let mut batch = Vec::new();
            let action = self
                .source
                .process_events(readiness, token, |event, _| batch.push(event))?;
            if batch.is_empty() {
                return Ok(action);
            }
            callback(batch, &mut ());
        }
        self.resume = Some(token);
        Ok(PostAction::Continue)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        Ok(self.resume.take().map(|token| (Readiness::EMPTY, token)))
    }
}

/// Keeps `input_devices` and the pointer-device counts in step with libinput.
/// Lives here rather than in the generic device-added path: the nested backend
/// posts a virtual pointer there that cannot be told relative from absolute.
pub(super) fn track_libinput_device(
    data: &mut DriftWm,
    event: &mut InputEvent<LibinputInputBackend>,
) {
    match event {
        InputEvent::DeviceAdded { device } => {
            data.configure_libinput_device(device);
            data.input_devices.push(device.clone());
            if device.has_capability(DeviceCapability::Pointer) {
                let kind = libinput_pointer_kind(device);
                tracing::info!(
                    "Pointer device {}: {}",
                    device.name(),
                    match kind {
                        Some(PointerMotionKind::Relative) => "relative",
                        Some(PointerMotionKind::Absolute) => "absolute",
                        None => "moves nothing, not counted",
                    }
                );
            }
        }
        InputEvent::DeviceRemoved { device } => {
            data.input_devices.retain(|d| d != device);
        }
        _ => return,
    }
    data.pointer_devices = count_pointer_devices(&data.input_devices);
}

fn libinput_pointer_kind(device: &Device) -> Option<PointerMotionKind> {
    pointer_motion_kind(
        device.has_capability(DeviceCapability::Pointer),
        device.config_accel_is_available(),
        device.config_calibration_has_matrix(),
    )
}

/// Recounted from the whole list rather than adjusted per event, so the counts
/// always agree with `input_devices`: a removal of a device the list does not
/// hold changes nothing.
fn count_pointer_devices(devices: &[Device]) -> PointerDevices {
    let mut counts = PointerDevices::default();
    for device in devices {
        match libinput_pointer_kind(device) {
            Some(PointerMotionKind::Relative) => counts.relative += 1,
            Some(PointerMotionKind::Absolute) => counts.absolute += 1,
            None => {}
        }
    }
    counts
}

/// Pops the devices libinput queued at seat assignment. Its fd turns readable
/// only with fd activity, and smithay's source acts only on its own
/// registration token, so until then no device would be handled. Pop only:
/// `dispatch` would read device fds and pull in real input this drops. The
/// rest of the queue is dropped: the initial lid/tablet-mode toggles are not
/// handled, and a tool already in proximity loses its initial proximity and
/// tip. Its motion still drives the pointer, but tablet-protocol clients learn
/// of the tool only once it leaves hover range and comes back. That loss is
/// accepted: this runs before the connector scan, so no output exists yet to
/// map the tool to. Collected before handling, since
/// configuring a device can queue events that belong to the source's first
/// readiness.
pub(super) fn take_startup_devices(
    libinput: &mut Libinput,
) -> Vec<InputEvent<LibinputInputBackend>> {
    libinput
        .filter_map(|event| match event {
            LibinputEvent::Device(DeviceEvent::Added(added)) => {
                let device = added.device();
                // These bypass smithay's source and so its log line.
                tracing::info!("New device {:?}", device.sysname());
                Some(InputEvent::DeviceAdded { device })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::calloop::generic::Generic;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::io::{self, Write};
    use std::os::unix::net::UnixStream;
    use std::rc::Rc;
    use std::time::Duration;

    /// Stands in for libinput: a byte on the socket is a readiness, and each pass
    /// on its own token drains the queue whole.
    struct FakeLibinput {
        fd: Generic<UnixStream>,
        queue: Rc<RefCell<VecDeque<u32>>>,
        /// Yields a fresh event on every pass: a device faster than handling.
        chatty: Rc<Cell<bool>>,
        passes: Rc<Cell<usize>>,
    }

    impl EventSource for FakeLibinput {
        type Event = u32;
        type Metadata = ();
        type Ret = ();
        type Error = io::Error;

        fn process_events<F>(
            &mut self,
            readiness: Readiness,
            token: Token,
            mut callback: F,
        ) -> io::Result<PostAction>
        where
            F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
        {
            let mut ours = false;
            self.fd.process_events(readiness, token, |_, _| {
                ours = true;
                Ok(PostAction::Continue)
            })?;
            if !ours {
                return Ok(PostAction::Continue);
            }
            self.passes.set(self.passes.get() + 1);
            if self.chatty.get() {
                self.queue.borrow_mut().push_back(0);
            }
            for event in self.queue.take() {
                callback(event, &mut ());
            }
            Ok(PostAction::Continue)
        }

        fn register(
            &mut self,
            poll: &mut Poll,
            token_factory: &mut TokenFactory,
        ) -> calloop::Result<()> {
            self.fd.register(poll, token_factory)
        }

        fn reregister(
            &mut self,
            poll: &mut Poll,
            token_factory: &mut TokenFactory,
        ) -> calloop::Result<()> {
            self.fd.reregister(poll, token_factory)
        }

        fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
            self.fd.unregister(poll)
        }
    }

    struct Harness {
        event_loop: EventLoop<'static, Vec<Vec<u32>>>,
        /// Kept open: a closed peer reads as a readiness.
        tx: UnixStream,
        queue: Rc<RefCell<VecDeque<u32>>>,
        chatty: Rc<Cell<bool>>,
        passes: Rc<Cell<usize>>,
        batches: Vec<Vec<u32>>,
    }

    impl Harness {
        fn new() -> Self {
            Self::replying(|_| None)
        }

        /// The loop callback queues `reply(event)` for each event it handles.
        fn replying(reply: impl Fn(u32) -> Option<u32> + 'static) -> Self {
            let (rx, tx) = UnixStream::pair().unwrap();
            let queue: Rc<RefCell<VecDeque<u32>>> = Rc::default();
            let chatty: Rc<Cell<bool>> = Rc::default();
            let passes: Rc<Cell<usize>> = Rc::default();
            let source = LibinputBatches {
                source: FakeLibinput {
                    // Edge: the byte is never read, so a later dispatch sees no
                    // readiness, as after libinput's dispatch drains its fd.
                    fd: Generic::new(rx, calloop::Interest::READ, calloop::Mode::Edge),
                    queue: queue.clone(),
                    chatty: chatty.clone(),
                    passes: passes.clone(),
                },
                resume: None,
            };
            let event_loop = EventLoop::try_new().unwrap();
            let replies = queue.clone();
            event_loop
                .handle()
                .insert_source(source, move |batch, _, batches: &mut Vec<Vec<u32>>| {
                    replies
                        .borrow_mut()
                        .extend(batch.iter().filter_map(|&event| reply(event)));
                    batches.push(batch);
                })
                .unwrap();
            Self {
                event_loop,
                tx,
                queue,
                chatty,
                passes,
                batches: Vec::new(),
            }
        }

        fn wake(&mut self) {
            self.tx.write_all(&[0]).unwrap();
        }

        /// Returns how many passes the stand-in made.
        fn dispatch(&mut self) -> usize {
            self.passes.set(0);
            self.event_loop
                .dispatch(Some(Duration::ZERO), &mut self.batches)
                .unwrap();
            self.passes.get()
        }
    }

    #[test]
    fn one_drain_arrives_as_one_batch_in_order() {
        let mut harness = Harness::new();
        harness.queue.borrow_mut().extend([1, 2, 3]);
        harness.wake();
        harness.dispatch();
        assert_eq!(harness.batches, [vec![1, 2, 3]]);
    }

    #[test]
    fn events_queued_while_handling_a_batch_arrive_in_the_same_dispatch() {
        let mut harness = Harness::replying(|event| (event == 1).then_some(2));
        harness.queue.borrow_mut().push_back(1);
        harness.wake();
        harness.dispatch();
        assert_eq!(harness.batches, [vec![1], vec![2]]);
    }

    #[test]
    fn a_chatty_source_gets_two_passes_per_readiness() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        assert_eq!(harness.dispatch(), 2, "passes in the dispatch");
    }

    #[test]
    fn a_chatty_source_gets_another_turn_without_a_new_readiness() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        harness.dispatch();
        assert_ne!(harness.dispatch(), 0, "passes in the next dispatch");
    }

    #[test]
    fn the_turns_stop_after_an_empty_pass() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        harness.dispatch();
        harness.chatty.set(false);
        let quieted = harness.dispatch();
        let idle = harness.dispatch();
        assert_eq!(
            (quieted, idle),
            (1, 0),
            "passes once the source goes quiet, then in the next dispatch"
        );
    }
}
