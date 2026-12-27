use std::cell::UnsafeCell;

use cpython_sys::PyObject;

#[repr(transparent)]
pub struct PyAny(UnsafeCell<PyObject>);

const _: () = {
    assert!(size_of::<PyAny>() == size_of::<PyObject>());
    assert!(align_of::<PyAny>() == align_of::<PyObject>());
    assert!(size_of::<*mut PyAny>() == size_of::<*mut PyObject>());
};
