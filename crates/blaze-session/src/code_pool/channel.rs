use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::Instant;

#[derive(Debug)]
pub(super) enum SendError<T> {
    Closed(T),
    Full { value: T },
    Stopped { value: T, stopped: std::io::Error },
}

#[derive(Debug)]
pub(super) enum RecvError {
    Closed {},
    Empty {},
    Stopped(
        #[expect(
            dead_code,
            reason = "retains the OS timeout or disconnect error for diagnostic Debug output"
        )]
        std::io::Error,
    ),
}

struct State<T> {
    pending: VecDeque<T>,
    closed: bool,
}

pub(super) struct Channel<T> {
    name: &'static str,
    capacity: usize,
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> Channel<T> {
    pub(super) fn new(name: &'static str, capacity: usize) -> Self {
        Self {
            name,
            capacity,
            state: Mutex::new(State { pending: VecDeque::with_capacity(capacity), closed: false }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn name(&self) -> &'static str {
        self.name
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        self.changed.notify_all();
    }

    pub(super) fn try_send(&self, value: T) -> Result<(), SendError<T>> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return Err(SendError::Closed(value));
        }
        if crate::check_cancelled().is_err() {
            return Err(SendError::Stopped {
                value,
                stopped: std::io::Error::from(std::io::ErrorKind::Interrupted),
            });
        }
        if state.pending.len() == self.capacity {
            return Err(SendError::Full { value });
        }
        state.pending.push_back(value);
        self.changed.notify_one();
        Ok(())
    }

    pub(super) fn send(&self, deadline: Instant, value: T) -> Result<(), SendError<T>> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if state.closed {
                return Err(SendError::Closed(value));
            }
            if crate::check_cancelled().is_err() {
                return Err(SendError::Stopped {
                    value,
                    stopped: std::io::Error::from(std::io::ErrorKind::Interrupted),
                });
            }
            if state.pending.len() < self.capacity {
                state.pending.push_back(value);
                self.changed.notify_one();
                return Ok(());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(SendError::Stopped {
                    value,
                    stopped: std::io::Error::from(std::io::ErrorKind::TimedOut),
                });
            };
            state = self
                .changed
                .wait_timeout(state, remaining.min(std::time::Duration::from_millis(25)))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    pub(super) fn try_recv(&self) -> Result<T, RecvError> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(value) = state.pending.pop_front() {
            self.changed.notify_one();
            Ok(value)
        } else if state.closed {
            Err(RecvError::Closed {})
        } else {
            Err(RecvError::Empty {})
        }
    }

    pub(super) fn recv(&self, deadline: Instant) -> Result<T, RecvError> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(value) = state.pending.pop_front() {
                self.changed.notify_one();
                return Ok(value);
            }
            if state.closed {
                return Err(RecvError::Closed {});
            }
            if crate::check_cancelled().is_err() {
                return Err(RecvError::Stopped(std::io::Error::from(
                    std::io::ErrorKind::Interrupted,
                )));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(RecvError::Stopped(std::io::Error::from(std::io::ErrorKind::TimedOut)));
            };
            state = self
                .changed
                .wait_timeout(state, remaining.min(std::time::Duration::from_millis(25)))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Channel, RecvError, SendError};
    use std::time::{Duration, Instant};

    #[test]
    fn bounded_handoff_closes_after_draining_pending_values() {
        let channel = Channel::new("test", 1);
        channel.try_send(1).unwrap();
        assert!(matches!(channel.try_send(2), Err(SendError::Full { value: 2 })));
        assert!(matches!(
            channel.send(Instant::now(), 3),
            Err(SendError::Stopped { value: 3, .. })
        ));
        channel.close();
        assert!(matches!(channel.try_send(4), Err(SendError::Closed(4))));
        assert_eq!(channel.recv(Instant::now() + Duration::from_millis(1)).unwrap(), 1);
        assert!(matches!(channel.try_recv(), Err(RecvError::Closed {})));
    }
}
