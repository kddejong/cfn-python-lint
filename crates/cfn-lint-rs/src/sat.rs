//! Conditions: decide CNF formulas for the template condition engine.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

/// Say that a search was cut short. An exhausted answer is unsatisfiable by
/// construction rather than by proof, so a caller prunes a scenario it could
/// not rule out and may miss a finding in it. That is worth saying out loud.
fn log_exhausted(py: Python<'_>, num_vars: u64, num_clauses: usize) {
    let report = || -> PyResult<()> {
        py.import("logging")?
            .call_method1("getLogger", ("cfnlint.conditions",))?
            .call_method1(
                "warning",
                (
                    "condition satisfiability gave up after %d decisions on a \
                     formula of %d variables and %d clauses; it was treated as \
                     unsatisfiable, so findings under it were not checked",
                    cfn_sat::DPLL_DECISION_BUDGET,
                    num_vars,
                    num_clauses,
                ),
            )?;
        Ok(())
    };
    // losing the warning must not lose the answer
    let _ = report();
}

/// Decide a DIMACS formula: clauses of signed 1-based ints.
/// Lets the Rust solver be compared against sympy on identical input.
#[pyfunction]
fn sat_solve(py: Python<'_>, clauses: Vec<Vec<i64>>) -> PyResult<bool> {
    let solver = cfn_sat::Solver::from_clauses(&clauses).map_err(value_error)?;
    let decision = solver.decide(&[]).map_err(value_error)?;
    if decision.exhausted {
        log_exhausted(py, solver.num_vars(), solver.num_clauses());
    }
    Ok(decision.satisfiable)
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
    fn is_satisfiable(
        &self,
        py: Python<'_>,
        assumptions: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let assumptions = match assumptions {
            Some(a) => literals(a)?,
            None => Vec::new(),
        };
        let decision = self.inner.decide(&assumptions).map_err(value_error)?;
        if decision.exhausted {
            log_exhausted(py, self.inner.num_vars(), self.inner.num_clauses());
        }
        Ok(decision.satisfiable)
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
