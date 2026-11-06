//! Conditions: decide CNF formulas for the template condition engine.

use pyo3::prelude::*;

/// Decide a DIMACS formula: clauses of signed 1-based ints.
/// Lets the Rust solver be compared against sympy on identical input.
#[pyfunction]
fn sat_solve(clauses: Vec<Vec<i64>>) -> PyResult<bool> {
    let mut f = cfn_sat::CnfFormula::new();
    let nvars = clauses
        .iter()
        .flatten()
        .map(|l| l.unsigned_abs())
        .max()
        .unwrap_or(0);
    for v in 1..=nvars {
        f.get_or_create_var(&v.to_string());
    }
    for clause in &clauses {
        f.add_clause(
            clause
                .iter()
                .map(|&l| ((l.unsigned_abs() - 1) as usize, l > 0))
                .collect(),
        );
    }
    Ok(f.is_satisfiable())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(sat_solve, m)?)?;
    Ok(())
}
