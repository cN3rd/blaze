/// Scoped scheduling for file splitting and outlining.
pub trait OutlinePar {
    /// Invoke work once for each job and join all callbacks before returning.
    /// Jobs may run in any order.
    fn for_each_mut<T: Send>(&self, jobs: &mut [T], work: impl Fn(&mut T) + Sync);
}
