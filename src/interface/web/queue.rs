//! What the user says while a turn runs. It waits here until the agent takes
//! it between two of its steps, or until the turn ends and it starts the next
//! one.

use super::events::{EventLog, UiEvent};
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

/// Messages that may wait in a session.
const MAX_WAITING: usize = 50;

/// What the user said, and how the reply to it will be presented.
pub(super) struct Said {
    pub(super) text: String,
    /// The reply will be read aloud.
    pub(super) spoken: bool,
    /// The title of the user's session whose agent wrote it, instead of the
    /// user.
    pub(super) from: Option<String>,
    /// The id of the turn it starts, once it does.
    pub(super) turn: Option<String>,
    /// Its id while it waited; `None` when it did not.
    queued: Option<String>,
}

impl Said {
    pub(super) fn new(text: String, spoken: bool) -> Self {
        Self {
            text,
            spoken,
            from: None,
            turn: None,
            queued: None,
        }
    }

    /// What the agent of the session titled `from` wrote.
    pub(super) fn by_agent(text: String, from: String) -> Self {
        Self {
            from: Some(from),
            ..Self::new(text, false)
        }
    }

    pub(super) fn event(&self) -> UiEvent {
        UiEvent::UserMessage {
            text: self.text.clone(),
            queued: self.queued.clone(),
            from: self.from.clone(),
            turn: self.turn.clone(),
        }
    }

    /// That it is not sent after all, when it waited.
    fn dropped(&self) -> Option<UiEvent> {
        self.queued.clone().map(|id| UiEvent::MessageDropped {
            id,
            text: self.text.clone(),
        })
    }
}

/// Whether the session works, and what waits meanwhile. Both are under one
/// lock, so a message never waits for a turn that has just ended.
#[derive(Default)]
struct State {
    working: bool,
    /// The user stopped the work since the last turn ended.
    stopped: bool,
    waiting: Vec<Said>,
}

/// Clones share the queue. What waits and what is dropped is shown in `log`.
#[derive(Clone)]
pub(super) struct Queue {
    state: Arc<Mutex<State>>,
    log: Arc<EventLog>,
}

/// What became of a message.
pub(super) enum Admission {
    /// Nothing runs: the caller starts a turn with it, and the messages that
    /// follow wait until `Working` ends.
    Start(Said, Working),
    /// It waits.
    Waits,
    /// Too many messages wait.
    Full,
}

impl Queue {
    pub(super) fn new(log: Arc<EventLog>) -> Self {
        Self {
            state: Arc::default(),
            log,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Take `said` for a turn, or let it wait.
    pub(super) fn admit(&self, said: Said) -> Admission {
        let mut state = self.lock();
        if !state.working {
            state.working = true;
            state.stopped = false;
            return Admission::Start(said, Working(Some(self.clone())));
        }
        if state.waiting.len() >= MAX_WAITING {
            return Admission::Full;
        }
        self.wait(&mut state, said);
        Admission::Waits
    }

    /// Let `said`, which joined a turn that runs again, wait for it.
    pub(super) fn wait_again(&self, said: Vec<Said>) {
        let mut state = self.lock();
        for said in said {
            self.wait(&mut state, said);
        }
    }

    /// Under the lock, so it is shown before the message can be taken.
    fn wait(&self, state: &mut State, mut said: Said) {
        let id = Uuid::new_v4().to_string();
        said.queued = Some(id.clone());
        self.log.push(UiEvent::MessageQueued {
            id,
            text: said.text.clone(),
        });
        state.waiting.push(said);
    }

    /// Let the caller start a turn, unless one runs. What the user says from
    /// here on waits for it.
    pub(super) fn start(&self) -> Option<Working> {
        let mut state = self.lock();
        if state.working {
            return None;
        }
        state.working = true;
        state.stopped = false;
        Some(Working(Some(self.clone())))
    }

    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        !self.lock().working
    }

    /// The waiting messages, oldest first, for the agent.
    pub(super) fn take(&self) -> Vec<Said> {
        std::mem::take(&mut self.lock().waiting)
    }

    /// The user stops the work: also what waits does not start a turn.
    /// False when nothing runs.
    pub(super) fn stop(&self) -> bool {
        let mut state = self.lock();
        state.stopped = state.working;
        state.working
    }

    /// Drop what waits, if the user stopped the work since this was last
    /// asked. What they say from here on starts a turn.
    pub(super) fn drop_if_stopped(&self) -> bool {
        let mut state = self.lock();
        let stopped = std::mem::take(&mut state.stopped);
        if stopped {
            self.drop_waiting(&mut state);
        }
        stopped
    }

    fn drop_waiting(&self, state: &mut State) {
        self.show_dropped(&std::mem::take(&mut state.waiting));
    }

    /// Show that `said` is not sent after all.
    pub(super) fn show_dropped(&self, said: &[Said]) {
        for event in said.iter().filter_map(Said::dropped) {
            self.log.push(event);
        }
    }
}

/// The session works: messages wait. Dropping it, as when the turn panics,
/// drops what waits and lets the next message start a turn.
pub(super) struct Working(Option<Queue>);

impl Working {
    /// What waited until the turn ended, to start the next one with, and
    /// `held`, what a turn needs. With nothing waiting the work ends, and
    /// `held` is released before a message can start a turn of its own.
    pub(super) fn next<T>(mut self, held: T) -> Option<(Vec<Said>, Self, T)> {
        let queue = self.0.take()?;
        let waiting = {
            let mut state = queue.lock();
            if state.waiting.is_empty() {
                drop(held);
                state.working = false;
                return None;
            }
            std::mem::take(&mut state.waiting)
        };
        Some((waiting, Self(Some(queue)), held))
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        if let Some(queue) = self.0.take() {
            let mut state = queue.lock();
            state.working = false;
            queue.drop_waiting(&mut state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Said {
        Said::new(text.into(), false)
    }

    fn queue() -> Queue {
        Queue::new(Arc::default())
    }

    fn texts(said: &[Said]) -> Vec<&str> {
        said.iter().map(|said| said.text.as_str()).collect()
    }

    /// How many messages the log shows as dropped.
    fn dropped(queue: &Queue) -> usize {
        let (events, _) = queue.log.subscribe(0);
        events
            .iter()
            .filter(|event| event.data.contains("message_dropped"))
            .count()
    }

    #[test]
    fn messages_wait_while_a_turn_runs_and_the_rest_start_the_next() {
        let queue = queue();
        let Admission::Start(first, working) = queue.admit(said("a")) else {
            panic!("the first message starts a turn");
        };
        assert!(first.queued.is_none());
        for text in ["b", "c"] {
            assert!(matches!(queue.admit(said(text)), Admission::Waits));
        }
        let (waiting, working, ()) = working.next(()).unwrap();
        assert_eq!(texts(&waiting), ["b", "c"]);
        assert!(waiting.iter().all(|said| said.queued.is_some()));
        assert!(working.next(()).is_none());
        assert!(matches!(queue.admit(said("d")), Admission::Start(..)));
    }

    #[test]
    fn a_turn_that_vanished_does_not_block_the_session() {
        let queue = queue();
        let Admission::Start(_, working) = queue.admit(said("a")) else {
            panic!("the first message starts a turn");
        };
        for _ in 0..MAX_WAITING {
            queue.admit(said("b"));
        }
        assert!(matches!(queue.admit(said("c")), Admission::Full));
        drop(working);
        assert_eq!(dropped(&queue), MAX_WAITING);
        assert!(matches!(queue.admit(said("d")), Admission::Start(..)));
    }

    #[test]
    fn stopping_drops_what_was_said_before_it_and_nothing_after() {
        let queue = queue();
        assert!(!queue.stop());
        let Admission::Start(_, working) = queue.admit(said("a")) else {
            panic!("the first message starts a turn");
        };
        assert!(!queue.drop_if_stopped());
        queue.admit(said("b"));
        assert!(queue.stop());
        assert!(queue.drop_if_stopped());
        queue.admit(said("c"));
        assert!(!queue.drop_if_stopped());
        assert_eq!(dropped(&queue), 1);
        let (waiting, _, ()) = working.next(()).unwrap();
        assert_eq!(texts(&waiting), ["c"]);
    }
}
