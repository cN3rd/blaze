//! QoS classes for worker pools.

/// The QoS class a thread runs at, where the OS has them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Qos {
    /// The edit path: a no-op, an edit's few tasks.
    Interactive,
    /// A cold build's fan-out: every core.
    Build,
    /// Compaction and pruning.
    Utility,
}
