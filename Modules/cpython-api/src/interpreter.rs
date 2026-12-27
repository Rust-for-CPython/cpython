//! Interpreter identity and finalization guards.

use std::ptr::NonNull;

use cpython_sys as ffi;

use crate::thread_state::ThreadState;

pub(crate) fn interpreter_id(tstate: &ThreadState) -> Option<i64> {
    // SAFETY: ThreadState::as_ptr identifies the attached state. Its
    // interpreter stays live through both non-reentrant lookups.
    let id = unsafe {
        ffi::PyInterpreterState_GetID(ffi::PyThreadState_GetInterpreter(tstate.as_ptr()))
    };
    (id >= 0).then_some(id)
}

/// Prevents interpreter finalization, including while the thread is detached.
pub(crate) struct InterpreterGuard(
    // Safety invariant: Owns one open guard for this interpreter.
    NonNull<ffi::PyInterpreterGuard>,
);

impl InterpreterGuard {
    /// # Safety-usable invariant
    /// On success the guard protects the current interpreter until closed.
    /// Failure leaves a Python exception set.
    pub(crate) fn from_current(_tstate: &mut ThreadState) -> Option<Self> {
        // SAFETY: The borrowed ThreadState witnesses the required attachment.
        // A non-null result transfers one guard to us for Drop to close.
        let guard = unsafe { ffi::PyInterpreterGuard_FromCurrent() };
        NonNull::new(guard).map(Self)
    }

    /// # Safety-usable invariant
    /// The guard is open for the duration of the borrow.
    pub(crate) fn as_ptr(&self) -> *mut ffi::PyInterpreterGuard {
        self.0.as_ptr()
    }
}

impl Drop for InterpreterGuard {
    fn drop(&mut self) {
        // SAFETY: We own this open guard. Any Attachment borrowing it has
        // already released its token. Close consumes the guard exactly once.
        unsafe { ffi::PyInterpreterGuard_Close(self.0.as_ptr()) }
    }
}
