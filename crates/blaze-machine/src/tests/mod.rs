//! Subsystem tests and deterministic simulation proofs for `blaze-machine`.

use core::num::NonZeroU32;

use crate::{CancelAction, Machine, RaceOutcome, Request, Stopped, Turn};

mod buchi;
mod composition;
mod graph;
mod lease;
mod myhill_nerode;
mod record;
mod task_frame;
mod terminals;
mod transport;
mod verified_race;
mod workflow;

// Shared by the transport, transcript recording and compiled workflow suites.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ConnToken {
    slot: u32,
    generation: NonZeroU32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TransportReq {
    Send { conn: ConnToken, offset: usize, len: usize },
    RecvWithTimeout { conn: ConnToken, timeout_ms: u32 },
    Close { conn: ConnToken },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NetErr {
    Reset,
    TimedOut,
    CloseFailed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TransportAns {
    Sent(Result<usize, NetErr>),
    RecvOrTimeout(RaceOutcome<Result<usize, NetErr>, ()>),
    Closed(Result<(), NetErr>),
}

impl Request for TransportReq {
    type Answer<'s> = TransportAns;
}

enum HttpExchange {
    Init { conn: ConnToken, req_len: usize, resp_target: usize },
    Sending { conn: ConnToken, sent: usize, req_len: usize, resp_target: usize },
    Receiving { conn: ConnToken, got: usize, resp_target: usize },
    Closing { outcome: Result<usize, NetErr> },
}

impl HttpExchange {
    fn new(conn: ConnToken, req_len: usize, resp_target: usize) -> Self {
        Self::Init { conn, req_len, resp_target }
    }
}

impl Machine for HttpExchange {
    type Req = TransportReq;
    type Out = usize;
    type Err = NetErr;

    fn start(self, _cx: &mut ()) -> Turn<Self, Self::Req, Self::Out, Self::Err> {
        match self {
            HttpExchange::Init { conn, req_len, resp_target } => Turn::Ask {
                request: TransportReq::Send { conn, offset: 0, len: req_len },
                next: HttpExchange::Sending { conn, sent: 0, req_len, resp_target },
            },
            HttpExchange::Sending { .. }
            | HttpExchange::Receiving { .. }
            | HttpExchange::Closing { .. } => unreachable!("start called on non-Init state"),
        }
    }

    fn resume(
        self,
        answer: TransportAns,
        _cx: &mut (),
    ) -> Turn<Self, Self::Req, Self::Out, Self::Err> {
        match (self, answer) {
            (
                HttpExchange::Sending { conn, sent, req_len, resp_target },
                TransportAns::Sent(Ok(n)),
            ) => {
                let next_sent = sent.saturating_add(n);
                if next_sent < req_len {
                    Turn::Ask {
                        request: TransportReq::Send {
                            conn,
                            offset: next_sent,
                            len: req_len - next_sent,
                        },
                        next: HttpExchange::Sending { conn, sent: next_sent, req_len, resp_target },
                    }
                } else {
                    Turn::Ask {
                        request: TransportReq::RecvWithTimeout { conn, timeout_ms: 500 },
                        next: HttpExchange::Receiving { conn, got: 0, resp_target },
                    }
                }
            }
            (HttpExchange::Sending { conn, .. }, TransportAns::Sent(Err(e))) => Turn::Ask {
                request: TransportReq::Close { conn },
                next: HttpExchange::Closing { outcome: Err(e) },
            },
            (
                HttpExchange::Receiving { conn, got, resp_target },
                TransportAns::RecvOrTimeout(RaceOutcome::First(Ok(n))),
            ) => {
                let next_got = got.saturating_add(n);
                if next_got < resp_target && n > 0 {
                    Turn::Ask {
                        request: TransportReq::RecvWithTimeout { conn, timeout_ms: 500 },
                        next: HttpExchange::Receiving { conn, got: next_got, resp_target },
                    }
                } else {
                    Turn::Ask {
                        request: TransportReq::Close { conn },
                        next: HttpExchange::Closing { outcome: Ok(next_got) },
                    }
                }
            }
            (
                HttpExchange::Receiving { conn, .. },
                TransportAns::RecvOrTimeout(RaceOutcome::First(Err(e))),
            ) => Turn::Ask {
                request: TransportReq::Close { conn },
                next: HttpExchange::Closing { outcome: Err(e) },
            },
            (
                HttpExchange::Receiving { conn, .. },
                TransportAns::RecvOrTimeout(RaceOutcome::Second(())),
            ) => Turn::Ask {
                request: TransportReq::Close { conn },
                next: HttpExchange::Closing { outcome: Err(NetErr::TimedOut) },
            },
            (HttpExchange::Closing { outcome }, TransportAns::Closed(close_res)) => {
                match (outcome, close_res) {
                    (Ok(n), Ok(())) => Turn::Done(n),
                    (Ok(_), Err(close_err)) => Turn::Fail(close_err),
                    (Err(io_err), _) => Turn::Fail(io_err),
                }
            }
            (HttpExchange::Init { .. }, _)
            | (
                HttpExchange::Sending { .. },
                TransportAns::RecvOrTimeout(_) | TransportAns::Closed(_),
            )
            | (HttpExchange::Receiving { .. }, TransportAns::Sent(_) | TransportAns::Closed(_))
            | (
                HttpExchange::Closing { .. },
                TransportAns::Sent(_) | TransportAns::RecvOrTimeout(_),
            ) => {
                unreachable!("answer always matches active waiting state")
            }
        }
    }

    fn on_cancel(
        self,
        _stopped: Stopped,
        _cx: &mut (),
    ) -> CancelAction<Turn<Self, Self::Req, Self::Out, Self::Err>> {
        match self {
            HttpExchange::Sending { conn, .. } | HttpExchange::Receiving { conn, .. } => {
                CancelAction::Cleanup(Turn::Ask {
                    request: TransportReq::Close { conn },
                    next: HttpExchange::Closing { outcome: Err(NetErr::Reset) },
                })
            }
            HttpExchange::Init { .. } | HttpExchange::Closing { .. } => CancelAction::Abandon,
        }
    }
}
