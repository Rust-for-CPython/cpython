//! Thread context tests exposed through _testrustapi.

use std::ffi::c_longlong;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::panic::resume_unwind;
use std::ptr;
use std::rc::Rc;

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
    method(
        c"test_thread_context",
        ffi::METH_NOARGS,
        test_thread_context,
        c"Check thread state, guard counts, and recovery from Rust panics.",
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

/// # Safety
/// The caller must satisfy the [Python method contract](super) for `METH_NOARGS`.
unsafe extern "C" fn test_thread_context(
    _module: *mut ffi::PyObject,
    _args: *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    // SAFETY: CPython calls us attached. Catch test panics here and report
    // them on the restored state. Py_GetConstant returns a new reference.
    unsafe {
        if catch_unwind(|| test_with_current()).is_err() {
            ffi::PyErr_SetString(
                ffi::PyExc_AssertionError,
                c"Rust thread context check failed".as_ptr(),
            );
            return ptr::null_mut();
        }
        ffi::Py_GetConstant(ffi::Py_CONSTANT_NONE)
    }
}

/// Run in a fresh Python subprocess so that guard counts are deterministic.
///
/// # Safety
/// The caller must be attached, allowed to run Python, and catch test panics.
unsafe fn test_with_current() {
    let main = current();
    assert!(!context_available());
    let ensure_count = || {
        assert_eq!(current(), main);
        // SAFETY: The caller's state is still attached. Only this thread
        // updates its ensure counter.
        unsafe { (*main).ensure.counter }
    };
    let initial = ensure_count();
    let run = |ctx: &mut ThreadContext<'_>| {
        assert_eq!(ensure_count(), initial + 1);
        // SAFETY: The increment confirms guarded entry, not cleanup.
        unsafe { test_context_operations(ctx) };
        ctx.interpreter_id()
    };
    // SAFETY: The caller is attached and permits reentrant Python execution.
    assert_eq!(unsafe { with_current(run) }, Ok(0));
    assert!(!context_available());
    assert_eq!(ensure_count(), initial);
    // SAFETY: Guarded entry restored the original attachment.
    assert_eq!(unsafe { guards() }, 0);

    // SAFETY: The caller is attached and permits nested callbacks.
    unsafe { with_current(test_nested_error) }.unwrap();
    let panic = catch_unwind(|| {
        // SAFETY: The preceding call restored the original attachment.
        unsafe { with_current(|ctx| ctx.detach(|| resume_unwind(Box::new(())))) }
    });
    assert!(panic.is_err());
    assert!(!context_available());
    assert_eq!(ensure_count(), initial);
    // SAFETY: Unwinding restored the original attachment for a fresh entry.
    assert_eq!(unsafe { with_current(|ctx| ctx.interpreter_id()) }, Ok(0));
    assert_eq!(current(), main);
    // SAFETY: The fresh entry returned attached to the same interpreter.
    assert_eq!(unsafe { guards() }, 0);
}

/// # Safety
/// The caller must supply a guarded context during ordinary execution.
unsafe fn test_context_operations<'py>(ctx: &mut ThreadContext<'py>) {
    // Both operations require exclusive access for the entire suspension.
    let _: fn(&mut ThreadContext<'py>, fn()) = ThreadContext::interop;
    let _: fn(&mut ThreadContext<'py>, fn()) = ThreadContext::detach;

    let state = current();
    assert_eq!(ctx.interpreter_id(), 0);
    // SAFETY: This test runs in an ordinary, attached callback.
    assert_eq!(unsafe { guards() }, 1);

    // Availability is local to this OS thread.
    assert!(context_available());
    assert!(!std::thread::spawn(context_available).join().unwrap());

    // Parking is allowed because no Rust code can observe the detachment.
    let byte = 0u8;
    let addr = (&raw const byte).cast();
    // SAFETY: Both one-byte reads use the same live, immutable byte. Park
    // accepts null park_arg, stops using the address before returning, and
    // restores our attachment without running callbacks.
    let status = unsafe { ffi::_PyParkingLot_Park(addr, addr, 1, 0, ptr::null_mut(), 1) };
    assert!(matches!(status, ffi::Py_PARK_TIMEOUT | ffi::Py_PARK_INTR));
    assert_eq!(current(), state);

    let local = Rc::new(42);
    let value = ctx.detach(|| {
        assert!(!context_available());
        assert!(current().is_null());
        local.clone()
    });
    assert!(Rc::ptr_eq(&value, &local));
    assert_eq!(current(), state);

    ctx.interop(|| {
        // Interop suspends the context without detaching the thread state.
        assert!(!context_available());
        assert_eq!(current(), state);
        let nested = |inner: &mut ThreadContext<'_>| {
            // SAFETY: Both callbacks are attached to the same interpreter.
            assert_eq!(unsafe { guards() }, 2);
            inner.detach(|| assert!(current().is_null()));
        };
        // SAFETY: Interop suspended the outer context without detaching.
        unsafe { with_current(nested) }.unwrap();
        assert!(!context_available());
        // SAFETY: The nested callback restored the outer attachment.
        assert_eq!(unsafe { guards() }, 1);
    });
    assert!(context_available());

    for detach in [false, true] {
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let fail = || resume_unwind(Box::new(()));
            if detach {
                ctx.detach(fail)
            } else {
                ctx.interop(fail)
            }
        }));
        assert!(panic.is_err());
        assert_eq!(current(), state);
        assert_eq!(ctx.interop(|| 42), 42);
    }
}

// A callback invoked during unwinding still owns its Python error indicator.
fn test_nested_error(ctx: &mut ThreadContext<'_>) {
    struct Callback;
    impl Drop for Callback {
        fn drop(&mut self) {
            // SAFETY: The outer callback is suspended and still attached.
            // Suspend the inner context too, since creating the exception
            // can reenter Python.
            unsafe {
                let _ = with_current(|inner| {
                    inner.interop(|| {
                        ffi::PyErr_SetString(ffi::PyExc_ValueError, c"nested".as_ptr());
                    });
                });
            }
        }
    }

    let panic = catch_unwind(AssertUnwindSafe(|| {
        ctx.interop(|| {
            let _callback = Callback;
            resume_unwind(Box::new(()));
        });
    }));
    assert!(panic.is_err());
    // SAFETY: The outer callback has resumed on the original state.
    unsafe {
        assert!(ffi::PyErr_Occurred() == ffi::PyExc_ValueError);
        ctx.interop(|| ffi::PyErr_Clear());
    }
}

/// # Safety-usable invariant
/// Returns this thread's attached state, or null while detached.
fn current() -> *mut ffi::PyThreadState {
    // SAFETY: This getter also works while detached.
    unsafe { ffi::PyThreadState_GetUnchecked() }
}

fn context_available() -> bool {
    // SAFETY: The getter only reads the calling OS thread's flag.
    unsafe { ffi::_PyRustContext_IsAvailable() }
}

/// # Safety
/// The caller must be attached to an interpreter that still admits guards.
unsafe fn guards() -> isize {
    // SAFETY: The attachment supplies a live interpreter. Guard admission
    // excludes the shutdown sentinel from the count.
    unsafe { ffi::_PyInterpreterState_GuardCountdown(ffi::PyInterpreterState_Get()) }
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
