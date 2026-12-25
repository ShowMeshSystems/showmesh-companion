use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::sync::{MutexGuard, PoisonError};

thread_local! {
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// `std::sync::Mutex` that counts, per thread, how many guards are held, so
/// `assert_none_held` can check a call that waits for the main thread.
#[derive(Debug, Default)]
pub struct Mutex<T>(std::sync::Mutex<T>);

pub struct Guard<'a, T>(MutexGuard<'a, T>);

impl<T> Mutex<T> {
    pub fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn lock(&self) -> Result<Guard<'_, T>, PoisonError<MutexGuard<'_, T>>> {
        let guard = self.0.lock()?;
        HELD.set(HELD.get() + 1);
        Ok(Guard(guard))
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        HELD.set(HELD.get() - 1);
    }
}

/// Call before anything that waits for the main thread. The main thread takes
/// these locks for menu clicks, so waiting for it with one held can deadlock.
/// Checked in debug builds and tests only.
pub fn assert_none_held() {
    debug_assert_eq!(
        HELD.get(),
        0,
        "an application lock is held across a call that waits for the main thread"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_lock_is_not_counted() {
        let (first, second) = (Mutex::new(1), Mutex::new(2));
        {
            let _first = first.lock().unwrap();
            *second.lock().unwrap() += 1;
            assert_eq!(HELD.get(), 1);
        }
        assert_none_held();
        assert_eq!(*second.lock().unwrap(), 3);
        assert_none_held();
    }

    #[test]
    fn a_lock_held_by_another_thread_is_not_counted() {
        let mutex = Mutex::new(1);
        let _guard = mutex.lock().unwrap();
        std::thread::scope(|scope| scope.spawn(assert_none_held).join().unwrap());
    }
}
