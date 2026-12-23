//! Says in the log when one turn of the event loop took long enough to freeze
//! input and every window.

use std::cell::Cell;
use std::convert::Infallible;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    self, EventIterator, EventSource, LoopHandle, Poll, PostAction, Readiness, Token, TokenFactory,
};

const SLOW_TURN: Duration = Duration::from_millis(250);

const REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// Notes when the loop wakes. `EventLoop::run` waits and dispatches in one
/// call, and only a source is told when the wait is over.
struct WakeMark(Rc<Cell<Option<Instant>>>);

impl EventSource for WakeMark {
    type Event = Infallible;
    type Metadata = ();
    type Ret = ();
    type Error = Infallible;

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_handle_events(&mut self, _: EventIterator<'_>) {
        self.0.set(Some(Instant::now()));
    }

    fn process_events<F>(&mut self, _: Readiness, _: Token, _: F) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        Ok(PostAction::Continue)
    }

    fn register(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn unregister(&mut self, _: &mut Poll) -> calloop::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct LoopWatch {
    woke: Rc<Cell<Option<Instant>>>,
    last_report: Option<Instant>,
    /// The longest slow turn not reported yet: when it ended, its callbacks, and
    /// what ran after them.
    longest: Option<(Instant, Duration, Duration)>,
}

impl LoopWatch {
    pub fn new<D>(handle: &LoopHandle<'_, D>) -> calloop::Result<Self> {
        let watch = Self::default();
        handle.insert_source(WakeMark(watch.woke.clone()), |event, _, _| match event {})?;
        Ok(watch)
    }

    /// End a turn whose callbacks had all run at `callbacks_done`. Returns the
    /// warning to log, if one is due.
    pub fn turn_done(&mut self, callbacks_done: Instant) -> Option<String> {
        let woke = self.woke.take()?;
        let now = Instant::now();
        self.report(
            now,
            callbacks_done.duration_since(woke),
            now.duration_since(callbacks_done),
        )
    }

    fn report(
        &mut self,
        now: Instant,
        callbacks: Duration,
        after_callbacks: Duration,
    ) -> Option<String> {
        let held = callbacks + after_callbacks;
        if held >= SLOW_TURN && self.longest.is_none_or(|(_, c, a)| held > c + a) {
            self.longest = Some((now, callbacks, after_callbacks));
        }
        if self
            .last_report
            .is_some_and(|last| now.duration_since(last) < REPORT_INTERVAL)
        {
            return None;
        }
        let (ended, callbacks, after_callbacks) = self.longest.take()?;
        self.last_report = Some(now);
        let ago = match now.duration_since(ended).as_secs() {
            0 => String::new(),
            secs => format!(" {secs} s ago"),
        };
        Some(format!(
            "event loop held for {} ms{ago} (callbacks {} ms, after callbacks {} ms): \
             input and windows were frozen",
            (callbacks + after_callbacks).as_millis(),
            callbacks.as_millis(),
            after_callbacks.as_millis(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_turn_is_slow_from_250_ms_in_all() {
        let now = Instant::now();
        assert_eq!(LoopWatch::default().report(now, 200 * MS, 49 * MS), None);
        assert_eq!(
            LoopWatch::default()
                .report(now, 200 * MS, 50 * MS)
                .as_deref(),
            Some(
                "event loop held for 250 ms (callbacks 200 ms, after callbacks 50 ms): \
                 input and windows were frozen"
            )
        );
    }

    #[test]
    fn slow_turns_within_ten_seconds_of_a_warning_share_the_next_one() {
        let mut watch = LoopWatch::default();
        let start = Instant::now();
        let mut at = |ms: u32, held: u32| watch.report(start + ms * MS, held * MS, Duration::ZERO);

        assert!(at(0, 300).is_some());
        assert_eq!(at(2_000, 400), None);
        assert_eq!(at(4_000, 900), None);
        assert_eq!(at(9_999, 500), None);
        let next = at(10_000, 1).expect("the interval is over");
        assert!(
            next.starts_with("event loop held for 900 ms 6 s ago "),
            "{next}"
        );
        assert_eq!(at(30_000, 1), None, "each slow turn is told once");
    }

    #[test]
    fn a_long_wait_is_not_a_slow_turn_and_a_long_callback_is() {
        let mut event_loop: EventLoop<()> = EventLoop::try_new().unwrap();
        let mut watch = LoopWatch::new(&event_loop.handle()).unwrap();

        event_loop.dispatch(300 * MS, &mut ()).unwrap();
        assert_eq!(watch.turn_done(Instant::now()), None);

        event_loop
            .handle()
            .insert_source(Timer::immediate(), |_, _, _| {
                std::thread::sleep(300 * MS);
                TimeoutAction::Drop
            })
            .unwrap();
        event_loop.dispatch(None, &mut ()).unwrap();
        let warning = watch.turn_done(Instant::now());
        assert!(warning.is_some(), "the callback held the loop for 300 ms");
    }
}
