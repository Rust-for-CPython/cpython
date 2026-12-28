//! Mutex tests exposed through _testrustapi.

use cpython_sys as ffi;

use super::method;
use super::thread_state::run_with_context;
use crate::sync::Mutex;
use crate::thread_state::ThreadContext;

pub(super) static METHODS: &[ffi::PyMethodDef] = &[
    method(
        c"test_mutex_semantics",
        ffi::METH_NOARGS,
        test_mutex_semantics,
        c"Check lock, try_lock and guard use while detached.",
    ),
    method(
        c"test_mutex_increment",
        ffi::METH_NOARGS,
        test_mutex_increment,
        c"Increment a shared counter under a Mutex while detached and return it.",
    ),
    ffi::PyMethodDef::zeroed(),
];

static COUNTER: Mutex<u64> = Mutex::new(0);

/// # Safety
/// The caller must satisfy the [Python method contract](super) for `METH_NOARGS`.
unsafe extern "C" fn test_mutex_semantics(
    _module: *mut ffi::PyObject,
    _args: *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    let run = |ctx: &mut ThreadContext<'_>| {
        let mutex = Mutex::new(vec![1]);
        assert!(!mutex.is_locked());
        let mut guard = mutex.lock(ctx);
        assert!(mutex.is_locked());
        assert!(mutex.try_lock().is_none());
        // The guard does not borrow the context, so it works while detached.
        ctx.detach(|| guard.push(2));
        assert_eq!(*guard, [1, 2]);
        drop(guard);
        assert!(!mutex.is_locked());
        let guard = mutex.try_lock().unwrap();
        assert!(mutex.is_locked());
        drop(guard);
        assert_eq!(mutex.into_inner(), [1, 2]);
        // SAFETY: Returns a new reference to None.
        unsafe { ffi::Py_GetConstant(ffi::Py_CONSTANT_NONE) }
    };
    // SAFETY: The method contract permits Python execution.
    unsafe { run_with_context(run) }
}

/// # Safety
/// The caller must satisfy the [Python method contract](super) for `METH_NOARGS`.
unsafe extern "C" fn test_mutex_increment(
    _module: *mut ffi::PyObject,
    _args: *mut ffi::PyObject,
) -> *mut ffi::PyObject {
    let run = |ctx: &mut ThreadContext<'_>| {
        let mut guard = COUNTER.lock(ctx);
        // Hold the lock detached so waiters block while this thread is
        // detached and other threads can run or stop the world.
        let value = ctx.detach(|| {
            std::thread::yield_now();
            *guard += 1;
            *guard
        });
        drop(guard);
        // SAFETY: The state is attached again and the call takes a plain value.
        unsafe { ffi::PyLong_FromUnsignedLongLong(value) }
    };
    // SAFETY: The method contract permits Python execution.
    unsafe { run_with_context(run) }
}
