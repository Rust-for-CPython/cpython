//! Thread state attachment and scoped access to an attached state.

use std::ffi::c_int;
use std::marker::PhantomData;
use std::ptr::NonNull;

use cpython_sys as ffi;

use crate::interpreter;
use crate::interpreter::InterpreterGuard;

/// Exclusive access to one attached Python thread state for a single callback.
///
/// Contexts from different callbacks cannot be substituted for each other.
///
/// ```compile_fail
/// use cpython_api::ThreadContext;
/// fn shorten<'long: 'short, 'short>(ctx: ThreadContext<'long>) -> ThreadContext<'short> {
///     ctx
/// }
/// ```
///
/// ```compile_fail
/// use cpython_api::ThreadContext;
/// fn lengthen<'long: 'short, 'short>(ctx: ThreadContext<'short>) -> ThreadContext<'long> {
///     ctx
/// }
/// ```
///
/// A context cannot be sent to or shared with another thread, even on
/// free-threaded builds.
///
/// ```compile_fail
/// use cpython_api::ThreadContext;
/// fn require_send<T: Send>() {}
/// require_send::<ThreadContext<'static>>();
/// ```
///
/// ```compile_fail
/// use cpython_api::ThreadContext;
/// fn require_sync<T: Sync>() {}
/// require_sync::<ThreadContext<'static>>();
/// ```
pub struct ThreadContext<'py> {
    // Safety invariant: While accessible, this context is available and
    // its protected state is attached to this OS thread.
    tstate: &'py mut ProtectedState,
    interpreter_id: i64,
    // *mut makes 'py invariant and prevents both Send and Sync.
    _marker: PhantomData<*mut &'py ()>,
}

impl ThreadContext<'_> {
    /// The interpreter's nonnegative ID within this Python runtime.
    pub fn interpreter_id(&self) -> i64 {
        self.interpreter_id
    }

    // TODO(emmatyping): Keep the raw operations private
    // until the public wrappers can capture Python exceptions
    // as owned PyErr values.

    /// Run `f` with no attached state on this thread.
    ///
    /// # Safety-usable invariant
    /// The state stays protected. On return or unwind, the original state
    /// is reattached before the context becomes available again.
    #[cfg_attr(not(feature = "_testrustapi"), expect(dead_code))]
    pub(crate) fn detach<R>(&mut self, f: impl FnOnce() -> R) -> R {
        // Locals drop in reverse order, including on unwind. The callback
        // cannot take either guard or use the exclusively borrowed context.
        let suspended = self.suspend();
        let _restore = suspended.tstate.save_thread();
        f()
    }

    /// Suspend without detaching so foreign code can reenter Rust.
    ///
    /// # Safety-usable invariant
    /// The original state stays protected. On return or unwind, resuming
    /// checks the exact attachment and aborts if it was not restored.
    #[cfg_attr(not(feature = "_testrustapi"), expect(dead_code))]
    pub(crate) fn interop<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let _suspended = self.suspend();
        f()
    }

    fn suspend(&mut self) -> Suspended<'_> {
        self.tstate.set_available(false);
        Suspended {
            tstate: self.tstate,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EntryError {
    Guard,
    Attach,
    Interpreter,
    Finalizing,
}

/// Run a Python callback with a fresh scoped context.
///
/// # Safety
/// The calling OS thread must have a live attached state and hold the GIL
/// if enabled. If `_PyRustContext_GetEntryMode` permits entry, the caller
/// must allow reentrant Python execution. This rules out calls from
/// `tp_traverse`, allocator hooks and asynchronous signal handlers, or
/// while holding locks or borrows that reentry could invalidate. Cleanup
/// entry must be synchronous on the finalizing state.
///
/// On return or unwind the original state is attached again. `Guard` and
/// `Interpreter` errors set a Python exception. `Attach` sets none.
/// `Finalizing` leaves the exception indicator unchanged. No entry error
/// invokes `f`.
///
/// The enclosing FFI callback must report Python exceptions according to
/// its C API contract. Panics propagate to the Rust caller. Catch them to
/// recover before they reach an `extern "C"` boundary, where they abort.
#[cfg_attr(not(feature = "_testrustapi"), expect(dead_code))]
pub(crate) unsafe fn with_current<R>(
    f: impl for<'py> FnOnce(&mut ThreadContext<'py>) -> R,
) -> Result<R, EntryError> {
    // SAFETY: The caller is attached. Entry keeps the state current, and
    // ensure refreshes the handle before further use. enter consumes the
    // handle before the callback can change the attachment.
    let mut state = unsafe { ThreadState::current() };

    // Check availability before guard acquisition can invoke allocator hooks.
    // Keep all three guards local. On return or unwind, protected leaves
    // the context, _attachment releases the token, then guard closes.
    let guard;
    let _attachment;
    match state.entry_mode() {
        ffi::_Py_RUST_ENTRY_GUARDED => {
            guard = InterpreterGuard::from_current(&mut state).ok_or(EntryError::Guard)?;
            _attachment = state.ensure(&guard).ok_or(EntryError::Attach)?;
        }
        // _PyRustContext_GetEntryMode admits cleanup only while the
        // finalizer is waiting for this synchronous callback to return.
        ffi::_Py_RUST_ENTRY_CLEANUP => {}
        _ => return Err(EntryError::Finalizing),
    }

    let interpreter_id = interpreter::interpreter_id(&state).ok_or(EntryError::Interpreter)?;
    let mut protected = state.enter();
    Ok(f(&mut ThreadContext {
        tstate: &mut protected,
        interpreter_id,
        _marker: PhantomData,
    }))
}

/// Borrowed handle to the current thread state during entry.
pub(crate) struct ThreadState(
    // Safety invariant: This is the live, attached state on the calling
    // OS thread whenever the handle is used.
    NonNull<ffi::PyThreadState>,
);

impl ThreadState {
    /// # Safety-usable invariant
    /// The pointer identifies the current attached state during the borrow.
    pub(crate) fn as_ptr(&self) -> *mut ffi::PyThreadState {
        self.0.as_ptr()
    }

    /// # Safety
    /// The caller must be attached and keep the returned state current
    /// whenever the handle is used.
    unsafe fn current() -> Self {
        // SAFETY: PyThreadState_Get always returns the attached state or aborts.
        Self(unsafe { NonNull::new_unchecked(ffi::PyThreadState_Get()) })
    }

    /// # Safety-usable invariant
    /// Returns the mode specified by `_PyRustContext_GetEntryMode` without
    /// running Python code or changing the exception indicator.
    fn entry_mode(&self) -> c_int {
        // SAFETY: The handle identifies the current attached callback state.
        unsafe { ffi::_PyRustContext_GetEntryMode(self.0.as_ptr()) }
    }

    /// # Safety-usable invariant
    /// On success, `self` identifies the ensured state until the attachment
    /// releases its token. Failure leaves the original attachment intact.
    fn ensure<'a>(&mut self, guard: &'a InterpreterGuard) -> Option<Attachment<'a>> {
        // SAFETY: InterpreterGuard::as_ptr supplies an open guard. We keep
        // it borrowed until releasing the token, only on success.
        let token = unsafe { ffi::PyThreadState_Ensure(guard.as_ptr()) };
        let attachment = Attachment {
            token: NonNull::new(token)?,
            _guard: guard,
        };
        // SAFETY: Ensure attached a state for the guarded interpreter.
        // Refresh the handle before use. The token itself is opaque.
        *self = unsafe { Self::current() };
        Some(attachment)
    }

    /// # Safety-usable invariant
    /// The returned guard protects this state even while suspended.
    fn enter(self) -> ProtectedState {
        // SAFETY: This is the attached state. Entry is covered by the
        // ensure token and guard or the synchronous finalizer callback.
        // Enter makes it available and adds one protection for Drop to undo.
        unsafe { ffi::_PyRustContext_Enter(self.0.as_ptr()) }
        ProtectedState(self.0)
    }
}

/// Restores the attachment that preceded a successful ensure.
struct Attachment<'guard> {
    // Safety invariant: This token belongs to one unreleased ensure on
    // this thread. Its interpreter guard stays open through release.
    token: NonNull<ffi::PyThreadStateToken>,
    _guard: &'guard InterpreterGuard,
}

impl Drop for Attachment<'_> {
    fn drop(&mut self) {
        // SAFETY: The ensured state is current after all suspensions and
        // protection have ended. Release consumes our token while _guard
        // is still borrowed, restoring the previous attachment.
        unsafe { ffi::PyThreadState_Release(self.token.as_ptr()) }
    }
}

/// One Rust entry, including any time spent suspended or detached.
struct ProtectedState(
    // Safety invariant: Enter protects this state from clearing and deletion
    // until Leave. Only a suspension may temporarily change the attachment.
    NonNull<ffi::PyThreadState>,
);

impl ProtectedState {
    fn set_available(&mut self, available: bool) {
        // SAFETY: The protected state stays live. SetAvailable checks the
        // attachment, GIL and previous flag before suspending or resuming.
        unsafe { ffi::_PyRustContext_SetAvailable(self.0.as_ptr(), available) }
    }

    fn save_thread(&mut self) -> SavedThread<'_> {
        // SAFETY: Suspension left this protected state attached. SaveThread
        // detaches and returns that same non-null state. SavedThread borrows
        // the protection until it has restored the attachment.
        let state = unsafe { NonNull::new_unchecked(ffi::PyEval_SaveThread()) };
        SavedThread {
            state,
            _borrow: PhantomData,
        }
    }
}

impl Drop for ProtectedState {
    fn drop(&mut self) {
        // SAFETY: All suspensions have ended and the state is current.
        // Leave clears availability and removes our one protection.
        unsafe { ffi::_PyRustContext_Leave(self.0.as_ptr()) }
    }
}

/// Makes the context unavailable without changing the attachment.
struct Suspended<'a> {
    // Safety invariant: The context stays exclusively borrowed until resume.
    tstate: &'a mut ProtectedState,
}

impl Drop for Suspended<'_> {
    fn drop(&mut self) {
        self.tstate.set_available(true);
    }
}

/// Restores the attachment before the enclosing suspension ends.
struct SavedThread<'a> {
    // Safety invariant: This state was detached by SaveThread on this OS
    // thread and remains protected for the duration of the borrow.
    state: NonNull<ffi::PyThreadState>,
    _borrow: PhantomData<&'a mut ProtectedState>,
}

impl Drop for SavedThread<'_> {
    fn drop(&mut self) {
        // SAFETY: The borrow keeps the saved state live. The callback has
        // finished on the same OS thread with no intervening attachment
        // left in place. Finalization cannot prevent reattachment here.
        // Either the interpreter guard excludes finalization or this is
        // the finalizing thread itself.
        unsafe { ffi::PyEval_RestoreThread(self.state.as_ptr()) }
    }
}
