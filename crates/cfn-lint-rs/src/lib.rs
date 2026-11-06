//! Native acceleration for cfn-lint.
//!
//! Every function here is optional: `cfnlint.accel` falls back to the pure
//! Python implementation when this module is absent, so a source install with
//! no Rust toolchain still works.

use pyo3::prelude::*;

/// Build identity, reported by `cfn-lint --info` so a user can tell whether
/// the native path is actually in use.
#[pyfunction]
fn build_info() -> (&'static str, &'static str) {
    (env!("CARGO_PKG_VERSION"), "abi3-py311")
}

#[pymodule]
fn _cfn_lint_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(build_info, m)?)?;
    Ok(())
}
