//! Conditions: decide CNF formulas for the template condition engine.

use pyo3::exceptions::PyValueError;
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

/// A DIMACS CNF formula built once and decided under per-query assumptions.
#[pyclass(module = "cfnlint._cfn_lint_rs")]
struct CnfSolver {
    inner: cfn_sat::Solver,
}

#[pymethods]
impl CnfSolver {
    #[new]
    fn new(clauses: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut inner = cfn_sat::Solver::new();
        for clause in clauses.try_iter()? {
            inner
                .add_clause(&literals(&clause?)?)
                .map_err(value_error)?;
        }
        Ok(Self { inner })
    }

    /// Decide the formula with each assumption held as a unit clause for this call only.
    #[pyo3(signature = (assumptions = None))]
    fn is_satisfiable(&self, assumptions: Option<&Bound<'_, PyAny>>) -> PyResult<bool> {
        let assumptions = match assumptions {
            Some(a) => literals(a)?,
            None => Vec::new(),
        };
        self.inner.is_satisfiable(&assumptions).map_err(value_error)
    }

    fn add_clause(&mut self, clause: &Bound<'_, PyAny>) -> PyResult<()> {
        self.inner
            .add_clause(&literals(clause)?)
            .map_err(value_error)
    }

    #[getter]
    fn num_clauses(&self) -> usize {
        self.inner.num_clauses()
    }

    #[getter]
    fn num_vars(&self) -> u64 {
        self.inner.num_vars()
    }

    fn __repr__(&self) -> String {
        format!(
            "CnfSolver(num_vars={}, num_clauses={})",
            self.inner.num_vars(),
            self.inner.num_clauses()
        )
    }
}

fn literals(obj: &Bound<'_, PyAny>) -> PyResult<Vec<i64>> {
    obj.try_iter()?.map(|lit| lit?.extract()).collect()
}

fn value_error(e: cfn_sat::ZeroLiteral) -> PyErr {
    PyValueError::new_err(e.to_string())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(sat_solve, m)?)?;
    m.add_class::<CnfSolver>()?;
    Ok(())
}
