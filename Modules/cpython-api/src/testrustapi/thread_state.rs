//! Thread context tests exposed through _testrustapi.

use std::ffi::CStr;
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
    method(
        c"test_forbidden_transition",
        ffi::METH_O,
        test_forbidden_transition,
        c"Attempt a forbidden transition. Run only in a subprocess.",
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

/// # Safety
/// The caller must satisfy the [Python method contract](super) for `METH_O`.
unsafe extern "C" fn test_forbidden_transition(
    _module: *mut ffi::PyObject,
    case: *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    // SAFETY: The argument is a live borrowed object. This getter checks
    // its type and rejects embedded NULs before we dispatch a fatal test.
    let name = unsafe { ffi::_PyUnicode_AsUTF8NoNUL(case) };
    if name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The argument keeps one immutable UTF-8 buffer live through
    // this call. It is readable through its trailing NUL, whose offset is
    // a nonnegative Py_ssize_t and therefore fits in isize.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    // SAFETY: This method is attached and permits reentry. The in-tree
    // runtime enforces the Rust transition checks. Raise ValueError if
    // the transition returns.
    unsafe {
        run_with_context(|ctx| {
            attempt_forbidden_transition(ctx, name);
            // Every recognized case should have terminated the process.
            ctx.interop(|| {
                ffi::PyErr_SetString(
                    ffi::PyExc_ValueError,
                    c"unknown or permitted transition".as_ptr(),
                );
                ptr::null_mut()
            })
        })
    }
}

/// # Safety
/// The caller must use the in-tree runtime with the Rust transition checks
/// in pycore_pystate.h enabled. Recognized cases deliberately cause fatal
/// errors and must run in a subprocess.
unsafe fn attempt_forbidden_transition(ctx: &mut ThreadContext<'_>, case: &[u8]) {
    // SAFETY: Python/ceval_gil.c retains the stable ABI declaration
    // PyAPI_FUNC(void) PyEval_ReleaseLock(void).
    unsafe extern "C" {
        fn PyEval_ReleaseLock();
    }

    match case {
        // SAFETY: GetEntryMode rejects reentry on this attached state
        // before acquiring a guard or invoking the callback.
        b"nested" => unsafe { with_current(|_| ()) }.unwrap(),
        // SAFETY: Detach rejects an available context before detaching.
        b"detach" => unsafe {
            ffi::PyEval_SaveThread();
        },
        // SAFETY: The availability check precedes any pending callback.
        b"pending" => unsafe {
            ffi::Py_MakePendingCalls();
        },
        // SAFETY: The suspended context still protects the attached state
        // and Clear checks for protection before touching its contents.
        b"clear" => ctx.interop(|| unsafe { ffi::PyThreadState_Clear(current()) }),
        b"delete" => {
            let state = current();
            // SAFETY: Delete rejects the protected, detached state before
            // assuming that it has been cleared.
            ctx.detach(|| unsafe { ffi::PyThreadState_Delete(state) });
        }
        b"restore" => {
            // SAFETY: Interop leaves the state attached. Resume checks for
            // a missing attachment before making the context available.
            ctx.interop(|| unsafe { ffi::PyEval_SaveThread() });
        }
        // SAFETY: SetAvailable rejects a duplicate resume on this state.
        b"resume-twice" => unsafe { ffi::_PyRustContext_SetAvailable(current(), true) },
        // SAFETY: ReleaseLock rejects an available context before unlocking.
        b"release-lock" => unsafe { PyEval_ReleaseLock() },
        // SAFETY: Interop starts attached. If the GIL is enabled, resume
        // checks that we still hold it even if the state is unchanged.
        b"gil" => ctx.interop(|| unsafe { PyEval_ReleaseLock() }),
        b"wrong-state" | b"clear-outer" => ctx.interop(|| {
            let clear_outer = case == b"clear-outer";
            if clear_outer {
                // SAFETY: Interop permits nested entry on the attached state.
                unsafe { with_current(|_| ()) }.unwrap();
            }
            // SAFETY: Swap attaches a new state for this interpreter.
            // The outer state remains protected after nested entry exits.
            // Clear rejects the protected state and resume rejects the swap.
            unsafe {
                let other = ffi::PyThreadState_New(ffi::PyInterpreterState_Get());
                assert!(!other.is_null());
                let outer = ffi::PyThreadState_Swap(other);
                if clear_outer {
                    ffi::PyThreadState_Clear(outer);
                }
            }
        }),
        _ => {}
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
