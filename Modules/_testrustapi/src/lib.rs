//! Python tests for the in-tree Rust API.

// TODO(emmatyping): once there is a safe module abstraction for the
// Rust API, this module should use that.

use std::ffi::c_int;
use std::ffi::c_void;
use std::ptr;

use cpython_api::testrustapi::METHOD_TABLES;
use cpython_sys as ffi;

// SAFETY: This extension alone defines the _testrustapi export hook.
// Its symbol and C signature match PySlot *PyModExport__testrustapi(void).
#[unsafe(no_mangle)]
pub extern "C" fn PyModExport__testrustapi() -> *mut ffi::PySlot {
    // The export ABI takes a mutable pointer, but the loader only reads
    // these slots. They and all referenced data are static and never change.
    static mut SLOTS: [ffi::PySlot; 6] = [
        slot(ffi::Py_mod_name, c"_testrustapi".as_ptr().cast_mut().cast()),
        slot(ffi::Py_mod_abi, (&raw const ABI).cast_mut().cast()),
        // Py_mod_exec recovers the int (*)(PyObject *) callback signature.
        slot(ffi::_Py_mod_exec, exec as *mut c_void),
        // CPython reads these two pointer values as integers, never as addresses.
        slot(
            ffi::_Py_mod_multiple_interpreters,
            ptr::without_provenance_mut(ffi::_Py_MOD_PER_INTERPRETER_GIL_SUPPORTED),
        ),
        slot(
            ffi::_Py_mod_gil,
            ptr::without_provenance_mut(ffi::_Py_MOD_GIL_NOT_USED),
        ),
        // SAFETY: PySlot_END has zero integer fields and a null pointer.
        // Both unions admit zero via sl_reserved and sl_ptr, respectively.
        unsafe { std::mem::zeroed() },
    ];
    (&raw mut SLOTS).cast()
}

/// # Safety
/// CPython must pass a live module with its interpreter attached for the
/// duration of this Py_mod_exec call. Returns -1 with an exception on error.
unsafe extern "C" fn exec(module: *mut ffi::PyObject) -> c_int {
    for methods in METHOD_TABLES {
        // SAFETY: The module is live and attached. METHOD_TABLES supplies
        // terminated tables with matching callbacks. CPython can retain
        // the read-only definitions and strings for the module's lifetime.
        if unsafe { ffi::PyModule_AddFunctions(module, methods.as_ptr().cast_mut()) } < 0 {
            return -1;
        }
    }
    0
}

static ABI: ffi::PyABIInfo = ffi::PyABIInfo {
    abiinfo_major_version: 1,
    abiinfo_minor_version: 0,
    flags: (ffi::PyABIInfo_DEFAULT_FLAGS | ffi::PyABIInfo_INTERNAL) as u16,
    build_version: ffi::_Py_VERSION_HEX,
    abi_version: ffi::_Py_VERSION_HEX,
};

// Equivalent to PySlot_PTR_STATIC. All our pointers have static lifetime.
const fn slot(id: u32, value: *mut c_void) -> ffi::PySlot {
    assert!(id <= u16::MAX as u32);
    ffi::PySlot {
        sl_id: id as u16,
        sl_flags: (ffi::PySlot_INTPTR | ffi::PySlot_STATIC) as u16,
        __bindgen_anon_1: ffi::PySlot__bindgen_ty_1 { sl_reserved: 0 },
        __bindgen_anon_2: ffi::PySlot__bindgen_ty_2 { sl_ptr: value },
    }
}
