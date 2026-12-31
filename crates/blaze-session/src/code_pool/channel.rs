use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use std::sync::Mutex;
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

pub(super) struct Channel<T> {
    name: &'static str,
    sender: Mutex<Option<Sender<T>>>,
    receiver: Receiver<T>,
}

impl<T> Channel<T> {
    pub(super) fn new(name: &'static str, capacity: usize) -> Self {
        let (sender, receiver) = crossbeam_channel::bounded(capacity);
        Self { name, sender: Mutex::new(Some(sender)), receiver }
    }

    pub(super) fn name(&self) -> &'static str {
        self.name
    }

    pub(super) fn close(&self) {
        self.sender.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    }

    pub(super) fn try_send(&self, value: T) -> Result<(), SendError<T>> {
        let sender = self.sender.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sender) = sender.as_ref() else {
            return Err(SendError::Closed(value));
        };
        if crate::check_cancelled().is_err() {
            return Err(SendError::Stopped {
                value,
                stopped: std::io::Error::from(std::io::ErrorKind::Interrupted),
            });
        }
        match sender.try_send(value) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(value)) => Err(SendError::Full { value }),
            Err(TrySendError::Disconnected(value)) => Err(SendError::Closed(value)),
        }
    }

    pub(super) fn send(&self, deadline: Instant, value: T) -> Result<(), SendError<T>> {
        let mut value = match self.try_send(value) {
            Ok(()) => return Ok(()),
            Err(SendError::Full { value }) => value,
            Err(error) => return Err(error),
        };
        loop {
            let sender =
                self.sender.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let Some(sender) = sender else {
                return Err(SendError::Closed(value));
            };
            if crate::check_cancelled().is_err() {
                return Err(SendError::Stopped {
                    value,
                    stopped: std::io::Error::from(std::io::ErrorKind::Interrupted),
                });
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(SendError::Stopped {
                    value,
                    stopped: std::io::Error::from(std::io::ErrorKind::TimedOut),
                });
            };
            match sender.send_timeout(value, remaining.min(std::time::Duration::from_millis(25))) {
                Ok(()) => return Ok(()),
                Err(crossbeam_channel::SendTimeoutError::Timeout(pending)) => value = pending,
                Err(crossbeam_channel::SendTimeoutError::Disconnected(pending)) => {
                    return Err(SendError::Closed(pending));
                }
            }
        }
    }

    pub(super) fn try_recv(&self) -> Result<T, RecvError> {
        match self.receiver.try_recv() {
            Ok(value) => Ok(value),
            Err(TryRecvError::Empty) => Err(RecvError::Empty {}),
            Err(TryRecvError::Disconnected) => Err(RecvError::Closed {}),
        }
    }

    pub(super) fn recv(&self, deadline: Instant) -> Result<T, RecvError> {
        loop {
            match self.try_recv() {
                Ok(value) => return Ok(value),
                Err(RecvError::Closed {}) => return Err(RecvError::Closed {}),
                Err(RecvError::Empty {}) => {}
                Err(RecvError::Stopped(_)) => unreachable!(),
            }
            if crate::check_cancelled().is_err() {
                return Err(RecvError::Stopped(std::io::Error::from(
                    std::io::ErrorKind::Interrupted,
                )));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(RecvError::Stopped(std::io::Error::from(std::io::ErrorKind::TimedOut)));
            };
            match self.receiver.recv_timeout(remaining.min(std::time::Duration::from_millis(25))) {
                Ok(value) => return Ok(value),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(RecvError::Closed {});
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Channel, RecvError, SendError};
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "manual contention benchmark"]
    fn contention_benchmark() {
        const ITEMS: usize = 100_000;
        let channel = Channel::new("benchmark", 64);
        let started = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let channel = &channel;
                scope.spawn(move || {
                    for i in 0..ITEMS {
                        channel.send(Instant::now() + Duration::from_secs(30), i).unwrap();
                    }
                });
            }
            for _ in 0..4 {
                let channel = &channel;
                scope.spawn(move || {
                    for _ in 0..ITEMS {
                        channel.recv(Instant::now() + Duration::from_secs(30)).unwrap();
                    }
                });
            }
        });
        eprintln!("channel contention: {:?}", started.elapsed());
    }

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
