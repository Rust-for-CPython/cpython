//! Safe Rust API for in-tree CPython extension modules.

mod interpreter;
mod object;
mod thread_state;

#[cfg(feature = "_testrustapi")]
#[doc(hidden)]
pub mod testrustapi;

pub use object::PyAny;
pub use thread_state::ThreadContext;
