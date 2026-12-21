//! Thread context tests exposed through _testrustapi.

use std::ffi::c_longlong;
use std::ptr;

use cpython_sys as ffi;

use super::method;
use crate::thread_state::EntryError;
use crate::thread_state::ThreadContext;
use crate::thread_state::with_current;

pub(super) static METHODS: &[ffi::PyMethodDef] = &[
    method(
        c"test_thread_callback",
        ffi::METH_O,
        test_thread_callback,
        c"Detach, reattach, then call the argument with the interpreter ID.",
    ),
    ffi::PyMethodDef::zeroed(),
];

/// # Safety
/// The caller must satisfy the [Python method contract](super) for `METH_O`.
unsafe extern "C" fn test_thread_callback(
    _module: *mut ffi::PyObject,
    callback: *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    let run = |ctx: &mut ThreadContext<'_>| {
        let detached = ctx.detach(|| current().is_null());
        let id: c_longlong = ctx.interpreter_id();
        // SAFETY: Interop permits reentry with the state attached. The
        // borrowed callback remains live, and "L" consumes a C long long.
        // Return the new reference or propagate the Python error.
        ctx.interop(|| unsafe {
            if !detached {
                ffi::PyErr_SetString(ffi::PyExc_AssertionError, c"still attached".as_ptr());
                return ptr::null_mut();
            }
            ffi::PyObject_CallFunction(callback, c"L".as_ptr(), id)
        })
    };
    // SAFETY: The callback has a live argument and an attached state.
    unsafe { run_with_context(run) }
}

/// # Safety-usable invariant
/// Returns this thread's attached state, or null while detached.
fn current() -> *mut ffi::PyThreadState {
    // SAFETY: This getter also works while detached.
    unsafe { ffi::PyThreadState_GetUnchecked() }
}

/// # Safety
/// The caller must satisfy the [Python method contract](super) and `run`
/// must follow its result and exception conventions.
unsafe fn run_with_context(
    run: impl for<'py> FnOnce(&mut ThreadContext<'py>) -> *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    // SAFETY: The method contract permits Python execution. with_current
    // returns attached even on failure. Preserve existing exceptions and
    // set one for the two failures that leave none.
    unsafe {
        match with_current(run) {
            Ok(result) => result,
            Err(EntryError::Guard | EntryError::Interpreter) => ptr::null_mut(),
            Err(EntryError::Attach) => ffi::PyErr_NoMemory(),
            Err(EntryError::Finalizing) => {
                ffi::PyErr_SetNone(ffi::PyExc_PythonFinalizationError);
                ptr::null_mut()
            }
        }
    }
}
