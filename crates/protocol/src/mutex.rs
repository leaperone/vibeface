use std::sync::{Mutex, MutexGuard, PoisonError};

/// Lock a `Mutex`, recovering the guard if a previous holder panicked.
///
/// Poison is not a logic error at the acquire site: a panic while holding the
/// lock would otherwise crash every later acquire. Call this instead of
/// `Mutex::lock().expect` / `unwrap`.
#[expect(
    clippy::disallowed_methods,
    reason = "this helper is the allowed std::sync::Mutex::lock entry point"
)]
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::lock;

    #[test]
    fn recovers_a_poisoned_mutex() {
        let mutex = std::sync::Mutex::new(1u32);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock(&mutex);
            panic!("poison the mutex");
        }));
        assert!(mutex.is_poisoned());
        *lock(&mutex) += 1;
        assert_eq!(*lock(&mutex), 2);
    }
}
