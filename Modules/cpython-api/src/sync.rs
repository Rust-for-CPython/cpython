//! Synchronization primitives that cooperate with interpreter attachment.

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::ops::DerefMut;
use std::ptr;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;

use cpython_sys as ffi;

use crate::thread_state::ThreadContext;

/// A mutex over `PyMutex`.
///
/// Blocking in [`Mutex::lock`] detaches the thread state while the thread is
/// parked, so a waiter can never prevent the GIL handoff or a stop-the-world
/// pause that the current holder needs to make progress. Never block on a
/// lock that does not do this while a thread state is attached.
///
/// The mutex is one byte plus `T`, does not poison, and is not reentrant.
/// Locking it twice on one thread deadlocks.
pub struct Mutex<T: ?Sized> {
    // Safety invariant: This is a valid PyMutex for the lifetime of the
    // value. It is only accessed through PyMutex functions or atomically.
    raw: UnsafeCell<ffi::PyMutex>,
    data: UnsafeCell<T>,
}

// SAFETY: The mutex provides exclusion, so sharing it only moves `T`
// between threads.
unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
// SAFETY: As above. Access to `T` is serialized by the lock.
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    /// Create an unlocked mutex.
    pub const fn new(value: T) -> Self {
        Self {
            raw: UnsafeCell::new(ffi::PyMutex { _bits: 0 }),
            data: UnsafeCell::new(value),
        }
    }

    /// Consume the mutex and return the value.
    pub fn into_inner(self) -> T {
        // Skip Drop, whose only job is to check that the lock is free,
        // which ownership already guarantees.
        let this = ManuallyDrop::new(self);
        // SAFETY: `this` is never used or dropped again, so this is the
        // only read of the value.
        unsafe { ptr::read(this.data.get()) }
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Block until the lock is acquired.
    ///
    /// The thread state is detached while blocked, so this is a detach
    /// point. It takes exclusive access to the context so that nothing
    /// borrowed from the attached state can be used across the call.
    ///
    /// The guard borrows only the mutex. Keep it across
    /// [`ThreadContext::detach`] to work on the data without the interpreter.
    pub fn lock<'a>(&'a self, _ctx: &mut ThreadContext<'_>) -> MutexGuard<'a, T> {
        // SAFETY: `raw` is a valid PyMutex. PyMutex_Lock detaches an attached
        // state while parked and reattaches it before returning.
        unsafe { ffi::PyMutex_Lock(self.raw.get()) };
        MutexGuard::new(self)
    }

    /// Acquire the lock if it is free. Never blocks, so needs no context.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        // SAFETY: `raw` is valid. PyMutex's first byte is its atomic state
        // word, so this is the same compare-and-swap as PyMutex_LockFast.
        let state = unsafe { AtomicU8::from_ptr(&raw mut (*self.raw.get())._bits) };
        state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| MutexGuard::new(self))
    }

    /// Whether any thread holds the lock. Only a hint without exclusion.
    pub fn is_locked(&self) -> bool {
        // SAFETY: `raw` is a valid PyMutex and the call does not block.
        unsafe { ffi::PyMutex_IsLocked(self.raw.get()) != 0 }
    }

    /// Mutable access without locking, via exclusive access to the mutex.
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: ?Sized> Drop for Mutex<T> {
    fn drop(&mut self) {
        debug_assert!(!self.is_locked(), "Mutex dropped while locked");
    }
}

/// Proof that the lock is held. Unlocks on drop.
///
/// Unlocking never blocks and needs no attached state. The guard cannot be
/// sent to another thread.
pub struct MutexGuard<'a, T: ?Sized> {
    // Safety invariant: This thread holds `mutex`'s lock until drop.
    mutex: &'a Mutex<T>,
    // A raw pointer keeps the guard !Send and !Sync.
    _not_send: PhantomData<*mut ()>,
}

// SAFETY: Sharing the guard only shares `&T`.
unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<'a, T: ?Sized> MutexGuard<'a, T> {
    /// Safety-usable invariant: callers have just acquired the lock.
    fn new(mutex: &'a Mutex<T>) -> Self {
        Self {
            mutex,
            _not_send: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: The held lock gives shared access for the borrow of `self`.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: The held lock gives exclusive access for the borrow of `self`.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: This guard holds the lock. PyMutex_Unlock does not block
        // and does not require an attached thread state.
        unsafe { ffi::PyMutex_Unlock(self.mutex.raw.get()) }
    }
}

/// The guard must stay on the locking thread.
///
/// ```compile_fail
/// fn require_send<T: Send>() {}
/// require_send::<cpython_api::MutexGuard<'static, u8>>();
/// ```
///
/// Locking needs a context, since it can detach.
///
/// ```compile_fail
/// static M: cpython_api::Mutex<u8> = cpython_api::Mutex::new(0);
/// let _ = M.lock();
/// ```
#[cfg(doctest)]
struct _CompileFail;
