//! Python test methods, grouped by API module.
//!
//! This module must live inside of cpython-api to allow
//! access to the internal Rust API for testing purposes.
//!
//! # Python method contract
//!
//! CPython calls each method with the module's interpreter attached and
//! permits Python execution. The module and any argument are borrowed for
//! the call. The second pointer is a live object for `METH_O` and null for
//! `METH_NOARGS`. Methods return a new reference on success or null with
//! an exception set on failure. No panic may unwind across the C boundary.

use cpython_sys as ffi;

mod sync;
mod thread_state;

// TODO(emmatyping): once there is a safe method abstraction for the
// Rust API, this module should use that.

/// # Safety-usable invariant
/// Each table ends with a null name. Its entries and strings are immutable
/// and static, and each callback satisfies the Python method contract above.
pub static METHOD_TABLES: &[&[ffi::PyMethodDef]] = &[sync::METHODS, thread_state::METHODS];

const fn method(
    name: &'static std::ffi::CStr,
    flags: std::ffi::c_int,
    func: unsafe extern "C" fn(*mut ffi::PyObject, *mut ffi::PyObject) -> *mut ffi::PyObject,
    doc: &'static std::ffi::CStr,
) -> ffi::PyMethodDef {
    // Only these conventions use the two-argument PyCFunction signature
    // with the argument semantics of our Python method contract.
    assert!(matches!(flags, ffi::METH_O | ffi::METH_NOARGS));
    ffi::PyMethodDef {
        ml_name: name.as_ptr().cast_mut(),
        ml_meth: ffi::PyMethodDefFuncPointer { PyCFunction: func },
        ml_flags: flags,
        ml_doc: doc.as_ptr().cast_mut(),
    }
}
