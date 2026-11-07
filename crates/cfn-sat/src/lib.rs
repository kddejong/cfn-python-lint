// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: MIT-0

//! Minimal CNF-based SAT solver, replacing sympy's satisfiable()/EncodedCNF.
//!
//! cfn-lint asks many easy satisfiability questions rather than a few hard
//! ones, so per-call cost matters more than search strength.

use std::collections::HashMap;

/// A boolean expression tree (before CNF conversion).
#[derive(Debug, Clone)]
pub enum Expr {
    Const(bool),
    Var(usize),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

/// A CNF formula: conjunction of clauses.
/// Each clause is a disjunction of literals (var_index, positive).
#[derive(Debug, Clone)]
pub struct CnfFormula {
    clauses: Vec<Vec<(usize, bool)>>,
    var_names: HashMap<String, usize>,
    num_vars: usize,
}

impl Default for CnfFormula {
    fn default() -> Self {
        Self::new()
    }
}

impl CnfFormula {
    pub fn new() -> Self {
        Self {
            clauses: Vec::new(),
            var_names: HashMap::new(),
            num_vars: 0,
        }
    }

    /// Get or create a variable index for a named variable.
    pub fn get_or_create_var(&mut self, name: &str) -> usize {
        if let Some(&idx) = self.var_names.get(name) {
            idx
        } else {
            let idx = self.num_vars;
            self.num_vars += 1;
            self.var_names.insert(name.to_string(), idx);
            idx
        }
    }

    /// Add a raw clause (disjunction of literals). An empty clause is false,
    /// so keeping it is what makes the formula unsatisfiable.
    pub fn add_clause(&mut self, clause: Vec<(usize, bool)>) {
        self.clauses.push(clause);
    }

    /// Convert an expression to CNF clauses and add them.
    pub fn add_expr(&mut self, expr: &Expr) {
        let clauses = expr_to_cnf(expr, &mut self.num_vars);
        self.clauses.extend(clauses);
    }

    /// Check if the formula is satisfiable using DPLL.
    pub fn is_satisfiable(&self) -> bool {
        self.decide().satisfiable
    }

    /// The answer together with whether the search was cut short.
    pub fn decide(&self) -> Decision {
        if self.clauses.is_empty() {
            return Decision {
                satisfiable: true,
                exhausted: false,
            };
        }
        dpll(&self.clauses, self.num_vars)
    }
}

/// Convert an expression to CNF clauses using Tseitin transformation.
fn expr_to_cnf(expr: &Expr, num_vars: &mut usize) -> Vec<Vec<(usize, bool)>> {
    let mut clauses = Vec::new();
    let root = tseitin(expr, &mut clauses, num_vars);
    // Assert the root literal is true
    clauses.push(vec![(root, true)]);
    clauses
}

/// Tseitin transformation: returns a variable index representing this expression.
fn tseitin(expr: &Expr, clauses: &mut Vec<Vec<(usize, bool)>>, num_vars: &mut usize) -> usize {
    match expr {
        Expr::Const(true) => {
            let v = fresh(num_vars);
            clauses.push(vec![(v, true)]);
            v
        }
        Expr::Const(false) => {
            let v = fresh(num_vars);
            clauses.push(vec![(v, false)]);
            v
        }
        Expr::Var(idx) => *idx,
        Expr::Not(inner) => {
            let inner_v = tseitin(inner, clauses, num_vars);
            let v = fresh(num_vars);
            // v <=> ~inner_v
            // v => ~inner_v: ~v | ~inner_v
            clauses.push(vec![(v, false), (inner_v, false)]);
            // ~inner_v => v: inner_v | v
            clauses.push(vec![(inner_v, true), (v, true)]);
            v
        }
        Expr::And(children) => {
            if children.is_empty() {
                let v = fresh(num_vars);
                clauses.push(vec![(v, true)]);
                return v;
            }
            if children.len() == 1 {
                return tseitin(&children[0], clauses, num_vars);
            }
            let child_vars: Vec<usize> = children
                .iter()
                .map(|c| tseitin(c, clauses, num_vars))
                .collect();
            let v = fresh(num_vars);
            // v => (c1 & c2 & ...): for each ci, ~v | ci
            for &cv in &child_vars {
                clauses.push(vec![(v, false), (cv, true)]);
            }
            // (c1 & c2 & ...) => v: ~c1 | ~c2 | ... | v
            let mut clause: Vec<(usize, bool)> = child_vars.iter().map(|&cv| (cv, false)).collect();
            clause.push((v, true));
            clauses.push(clause);
            v
        }
        Expr::Or(children) => {
            if children.is_empty() {
                let v = fresh(num_vars);
                clauses.push(vec![(v, false)]);
                return v;
            }
            if children.len() == 1 {
                return tseitin(&children[0], clauses, num_vars);
            }
            let child_vars: Vec<usize> = children
                .iter()
                .map(|c| tseitin(c, clauses, num_vars))
                .collect();
            let v = fresh(num_vars);
            // v => (c1 | c2 | ...): ~v | c1 | c2 | ...
            let mut clause: Vec<(usize, bool)> = child_vars.iter().map(|&cv| (cv, true)).collect();
            clause.push((v, false));
            clauses.push(clause);
            // (c1 | c2 | ...) => v: for each ci, ~ci | v
            for &cv in &child_vars {
                clauses.push(vec![(cv, false), (v, true)]);
            }
            v
        }
    }
}

/// A DIMACS literal of 0, which names no variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroLiteral;

impl std::fmt::Display for ZeroLiteral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("0 is not a valid literal")
    }
}

impl std::error::Error for ZeroLiteral {}

/// A DIMACS CNF formula decided under per-query assumptions that never modify it.
#[derive(Debug, Clone, Default)]
pub struct Solver {
    clauses: Vec<Vec<(usize, bool)>>,
    // DIMACS variables are remapped densely so a large literal cannot size the assignment.
    vars: HashMap<u64, usize>,
    max_var: u64,
}

impl Solver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a formula from DIMACS clauses: signed, 1-based, negative is negated.
    pub fn from_clauses<I, C>(clauses: I) -> Result<Self, ZeroLiteral>
    where
        I: IntoIterator<Item = C>,
        C: AsRef<[i64]>,
    {
        let mut solver = Self::new();
        for clause in clauses {
            solver.add_clause(clause.as_ref())?;
        }
        Ok(solver)
    }

    /// Add a DIMACS clause. An empty clause makes the formula unsatisfiable.
    pub fn add_clause(&mut self, clause: &[i64]) -> Result<(), ZeroLiteral> {
        if clause.contains(&0) {
            return Err(ZeroLiteral);
        }
        let mut literals: Vec<(usize, bool)> = clause
            .iter()
            .map(|&lit| (self.var_index(lit.unsigned_abs()), lit > 0))
            .collect();
        literals.sort_unstable();
        literals.dedup();
        self.clauses.push(literals);
        Ok(())
    }

    pub fn num_clauses(&self) -> usize {
        self.clauses.len()
    }

    /// The largest variable number used by any clause, as in a DIMACS header.
    pub fn num_vars(&self) -> u64 {
        self.max_var
    }

    /// Decide the formula with each assumption held as a unit clause for this query only.
    pub fn is_satisfiable(&self, assumptions: &[i64]) -> Result<bool, ZeroLiteral> {
        self.decide(assumptions).map(|d| d.satisfiable)
    }

    /// The answer together with whether the search was cut short.
    pub fn decide(&self, assumptions: &[i64]) -> Result<Decision, ZeroLiteral> {
        if assumptions.contains(&0) {
            return Err(ZeroLiteral);
        }
        let mut assignment: Vec<Option<bool>> = vec![None; self.vars.len()];
        // Variables absent from the formula only matter if assumed both ways.
        let mut unbound: HashMap<u64, Option<bool>> = HashMap::new();
        for &lit in assumptions {
            let var = lit.unsigned_abs();
            let value = lit > 0;
            let slot = match self.vars.get(&var) {
                Some(&idx) => &mut assignment[idx],
                None => unbound.entry(var).or_default(),
            };
            match *slot {
                Some(current) if current != value => {
                    return Ok(Decision {
                        satisfiable: false,
                        exhausted: false,
                    })
                }
                _ => *slot = Some(value),
            }
        }
        Ok(dpll_from(&self.clauses, assignment))
    }

    fn var_index(&mut self, var: u64) -> usize {
        self.max_var = self.max_var.max(var);
        let next = self.vars.len();
        *self.vars.entry(var).or_insert(next)
    }
}

fn fresh(num_vars: &mut usize) -> usize {
    let v = *num_vars;
    *num_vars += 1;
    v
}

/// Maximum number of DPLL decisions (branching steps) before the solver bails.
/// A pathological formula has 2^N worst-case behavior. On exhaustion the
/// formula is reported unsatisfiable, so a caller prunes the scenario rather
/// than validating one it cannot rule out: in cfn-lint a reported error that
/// turns out to be unreachable is worse than a missed one. `Decision` carries
/// the exhaustion so a caller can say so rather than trust the answer.
pub const DPLL_DECISION_BUDGET: usize = 100_000;

/// A satisfiability answer, and whether the search ran out of budget reaching
/// it. An exhausted answer is unsatisfiable by construction, not by proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub satisfiable: bool,
    pub exhausted: bool,
}

/// DPLL SAT solver.
fn dpll(clauses: &[Vec<(usize, bool)>], num_vars: usize) -> Decision {
    dpll_from(clauses, vec![None; num_vars])
}

/// DPLL starting from a partial assignment.
fn dpll_from(clauses: &[Vec<(usize, bool)>], mut assignment: Vec<Option<bool>>) -> Decision {
    let mut budget = DPLL_DECISION_BUDGET;
    let satisfiable = dpll_inner(clauses, &mut assignment, &mut budget);
    Decision {
        // the budget is spent only by reaching zero, so zero means we stopped
        // searching rather than finished
        exhausted: budget == 0,
        satisfiable: satisfiable && budget > 0,
    }
}

fn dpll_inner(
    clauses: &[Vec<(usize, bool)>],
    assignment: &mut Vec<Option<bool>>,
    budget: &mut usize,
) -> bool {
    // Unit propagation
    loop {
        let mut changed = false;

        // Check for empty clause (unsatisfiable) or all satisfied
        let mut all_satisfied = true;
        for clause in clauses {
            let mut satisfied = false;
            let mut unset_count = 0;
            let mut last_unset: Option<(usize, bool)> = None;

            for &(var, positive) in clause {
                if let Some(val) = assignment[var] {
                    if val == positive {
                        satisfied = true;
                        break;
                    }
                } else {
                    unset_count += 1;
                    last_unset = Some((var, positive));
                }
            }

            if satisfied {
                continue;
            }

            all_satisfied = false;

            if unset_count == 0 {
                return false; // Empty clause — unsatisfiable
            }

            if unset_count == 1 {
                // Unit clause — must set this literal
                let (var, positive) = last_unset.unwrap();
                assignment[var] = Some(positive);
                changed = true;
            }
        }

        if all_satisfied {
            return true;
        }

        if !changed {
            break;
        }
    }

    // Check current state
    let mut all_satisfied = true;
    for clause in clauses {
        let mut satisfied = false;
        let mut has_unset = false;

        for &(var, positive) in clause {
            if let Some(val) = assignment[var] {
                if val == positive {
                    satisfied = true;
                    break;
                }
            } else {
                has_unset = true;
            }
        }

        if !satisfied {
            if !has_unset {
                return false;
            }
            all_satisfied = false;
        }
    }

    if all_satisfied {
        return true;
    }

    // Pick an unassigned variable
    let var = match assignment.iter().position(|a| a.is_none()) {
        Some(v) => v,
        None => return false,
    };

    // Budget exhausted: stop searching. dpll_from turns this into an
    // unsatisfiable answer flagged as exhausted.
    if *budget == 0 {
        return false;
    }
    *budget -= 1;

    // Try true
    let saved: Vec<Option<bool>> = assignment.clone();
    assignment[var] = Some(true);
    if dpll_inner(clauses, assignment, budget) {
        return true;
    }

    // Try false
    *assignment = saved;
    assignment[var] = Some(false);
    dpll_inner(clauses, assignment, budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_formula() {
        let cnf = CnfFormula::new();
        assert!(cnf.is_satisfiable());
    }

    #[test]
    fn test_single_var() {
        let mut cnf = CnfFormula::new();
        let v = cnf.get_or_create_var("a");
        cnf.add_clause(vec![(v, true)]);
        assert!(cnf.is_satisfiable());
    }

    #[test]
    fn test_contradiction() {
        let mut cnf = CnfFormula::new();
        let v = cnf.get_or_create_var("a");
        cnf.add_clause(vec![(v, true)]);
        cnf.add_clause(vec![(v, false)]);
        assert!(!cnf.is_satisfiable());
    }

    #[test]
    fn test_nand() {
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let b = cnf.get_or_create_var("b");
        // NAND: ~a | ~b
        cnf.add_clause(vec![(a, false), (b, false)]);
        // Both must be true
        cnf.add_clause(vec![(a, true)]);
        cnf.add_clause(vec![(b, true)]);
        assert!(!cnf.is_satisfiable());
    }

    #[test]
    fn test_nand_one_true() {
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let b = cnf.get_or_create_var("b");
        cnf.add_clause(vec![(a, false), (b, false)]);
        cnf.add_clause(vec![(a, true)]);
        // b can be false, so satisfiable
        assert!(cnf.is_satisfiable());
    }

    #[test]
    fn test_expr_and() {
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let b = cnf.get_or_create_var("b");
        let expr = Expr::And(vec![Expr::Var(a), Expr::Var(b)]);
        cnf.add_expr(&expr);
        assert!(cnf.is_satisfiable());
    }

    #[test]
    fn test_expr_contradiction() {
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let expr = Expr::And(vec![Expr::Var(a), Expr::Not(Box::new(Expr::Var(a)))]);
        cnf.add_expr(&expr);
        assert!(!cnf.is_satisfiable());
    }

    #[test]
    fn test_expr_or() {
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let b = cnf.get_or_create_var("b");
        // a must be false
        cnf.add_clause(vec![(a, false)]);
        // a OR b must be true
        let expr = Expr::Or(vec![Expr::Var(a), Expr::Var(b)]);
        cnf.add_expr(&expr);
        // b must be true to satisfy
        assert!(cnf.is_satisfiable());
    }

    #[test]
    fn test_implies_via_cnf() {
        // Test: A => B (equivalent to ~A | B)
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        let b = cnf.get_or_create_var("b");
        // A is true
        cnf.add_clause(vec![(a, true)]);
        // A => B
        cnf.add_clause(vec![(a, false), (b, true)]);
        // NOT B
        cnf.add_clause(vec![(b, false)]);
        // Should be unsatisfiable (A=true, A=>B, ~B is contradiction)
        assert!(!cnf.is_satisfiable());
    }

    // ── C40: DPLL decision budget prevents 2^N worst-case hangs ──

    fn run_bool_with_timeout<F: FnOnce() -> bool + Send + 'static>(secs: u64, f: F) -> bool {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        use std::time::Duration;
        let (tx, rx) = channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        match rx.recv_timeout(Duration::from_secs(secs)) {
            Ok(v) => {
                handle.join().unwrap();
                v
            }
            Err(RecvTimeoutError::Timeout) => {
                panic!("did not finish within {secs}s — DPLL decision budget likely regressed")
            }
            Err(RecvTimeoutError::Disconnected) => {
                handle.join().unwrap();
                unreachable!("worker thread disconnected without producing a result")
            }
        }
    }

    #[test]
    fn test_dpll_decision_budget_bails_on_pigeonhole() {
        // Pigeonhole: 11 pigeons into 10 holes is UNSATISFIABLE, but naive DPLL
        // (no clause learning / symmetry breaking) needs far more than the decision
        // budget to prove it. The budget makes the solver bail out and conservatively
        // report the formula satisfiable rather than exploring 2^N assignments.
        let sat = run_bool_with_timeout(30, || {
            let mut cnf = CnfFormula::new();
            let pigeons = 11usize;
            let holes = 10usize;
            let vars: Vec<Vec<usize>> = (0..pigeons)
                .map(|i| {
                    (0..holes)
                        .map(|j| cnf.get_or_create_var(&format!("p_{i}_{j}")))
                        .collect()
                })
                .collect();
            // Each pigeon occupies at least one hole.
            for row in &vars {
                cnf.add_clause(row.iter().map(|&v| (v, true)).collect());
            }
            // No two pigeons share a hole.
            // `j` indexes the hole (inner) dimension across several pigeon rows
            // (vars[i1][j], vars[i2][j]), so it can't be rewritten as a single
            // iterator over `vars`.
            #[allow(clippy::needless_range_loop)]
            for j in 0..holes {
                for i1 in 0..pigeons {
                    for i2 in (i1 + 1)..pigeons {
                        cnf.add_clause(vec![(vars[i1][j], false), (vars[i2][j], false)]);
                    }
                }
            }
            cnf.is_satisfiable()
        });
        assert!(
            !sat,
            "budget exhaustion should report unsatisfiable, so a caller prunes"
        );
    }

    #[test]
    fn test_solver_empty_formula_is_satisfiable() {
        let solver = Solver::new();
        assert!(solver.is_satisfiable(&[]).unwrap());
        assert_eq!(solver.num_clauses(), 0);
        assert_eq!(solver.num_vars(), 0);
    }

    #[test]
    fn test_solver_empty_clause_is_unsatisfiable() {
        let solver = Solver::from_clauses([vec![1, 2], vec![]]).unwrap();
        assert!(!solver.is_satisfiable(&[]).unwrap());
        assert_eq!(solver.num_clauses(), 2);
    }

    #[test]
    fn test_solver_rejects_zero_literal() {
        assert_eq!(Solver::from_clauses([vec![1, 0]]).unwrap_err(), ZeroLiteral);
        let mut solver = Solver::from_clauses([vec![1]]).unwrap();
        assert_eq!(solver.add_clause(&[2, 0, 3]), Err(ZeroLiteral));
        assert_eq!(solver.num_clauses(), 1);
        assert_eq!(solver.num_vars(), 1);
        assert_eq!(solver.is_satisfiable(&[0]), Err(ZeroLiteral));
    }

    #[test]
    fn test_solver_dimacs_signs() {
        // (1 | 2) & ~1
        let solver = Solver::from_clauses([vec![1, 2], vec![-1]]).unwrap();
        assert!(solver.is_satisfiable(&[]).unwrap());
        assert!(solver.is_satisfiable(&[2]).unwrap());
        assert!(!solver.is_satisfiable(&[-2]).unwrap());
        assert!(!solver.is_satisfiable(&[1]).unwrap());
    }

    #[test]
    fn test_solver_assumptions_do_not_persist() {
        // 1 xor 2
        let solver = Solver::from_clauses([vec![1, 2], vec![-1, -2]]).unwrap();
        assert!(solver.is_satisfiable(&[]).unwrap());
        assert!(!solver.is_satisfiable(&[1, 2]).unwrap());
        assert!(solver.is_satisfiable(&[1]).unwrap());
        assert!(solver.is_satisfiable(&[-1]).unwrap());
        assert!(!solver.is_satisfiable(&[-1, -2]).unwrap());
        assert!(solver.is_satisfiable(&[]).unwrap());
        assert_eq!(solver.num_clauses(), 2);
    }

    #[test]
    fn test_solver_contradictory_assumptions() {
        let solver = Solver::from_clauses([vec![1, 3]]).unwrap();
        assert!(!solver.is_satisfiable(&[3, -3]).unwrap());
        assert!(!solver.is_satisfiable(&[-9, 9]).unwrap());
        assert!(solver.is_satisfiable(&[9, 9, -1]).unwrap());
        assert!(Solver::new().is_satisfiable(&[5]).unwrap());
        assert!(!Solver::new().is_satisfiable(&[5, -5]).unwrap());
    }

    #[test]
    fn test_solver_add_clause_after_queries() {
        let mut solver = Solver::from_clauses([vec![1, 2]]).unwrap();
        assert!(solver.is_satisfiable(&[-1]).unwrap());
        solver.add_clause(&[-2]).unwrap();
        assert!(!solver.is_satisfiable(&[-1]).unwrap());
        assert!(solver.is_satisfiable(&[]).unwrap());
    }

    #[test]
    fn test_solver_sparse_and_duplicate_literals() {
        let solver =
            Solver::from_clauses([vec![i64::MAX, i64::MAX], vec![-i64::MAX], vec![7, -7]]).unwrap();
        assert_eq!(solver.num_vars(), i64::MAX as u64);
        assert!(!solver.is_satisfiable(&[]).unwrap());
    }

    #[test]
    fn test_solver_matches_cnf_formula() {
        let clauses: Vec<Vec<i64>> = vec![vec![1, -2, 3], vec![-1, 2], vec![-3, -2], vec![2, 3]];
        let solver = Solver::from_clauses(&clauses).unwrap();
        for a in [-1i64, 1] {
            for b in [-2i64, 2] {
                for c in [-3i64, 3] {
                    let mut cnf = CnfFormula::new();
                    for v in 1..=3 {
                        cnf.get_or_create_var(&v.to_string());
                    }
                    for clause in clauses.iter().chain([vec![a], vec![b], vec![c]].iter()) {
                        cnf.add_clause(
                            clause
                                .iter()
                                .map(|&l| ((l.unsigned_abs() - 1) as usize, l > 0))
                                .collect(),
                        );
                    }
                    assert_eq!(
                        solver.is_satisfiable(&[a, b, c]).unwrap(),
                        cnf.is_satisfiable(),
                        "assumptions {a} {b} {c}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_cnf_formula_empty_clause_is_unsat() {
        let mut cnf = CnfFormula::new();
        let v = cnf.get_or_create_var("a");
        cnf.add_clause(vec![(v, true)]);
        cnf.add_clause(Vec::new());
        assert!(!cnf.is_satisfiable());
    }

    #[test]
    fn test_cnf_formula_no_clauses_is_sat() {
        assert!(CnfFormula::new().is_satisfiable());
    }

    #[test]
    fn test_small_unsat_still_correct_under_budget() {
        // A small UNSAT instance is well under budget, so correctness is preserved.
        let mut cnf = CnfFormula::new();
        let a = cnf.get_or_create_var("a");
        cnf.add_clause(vec![(a, true)]);
        cnf.add_clause(vec![(a, false)]);
        assert!(!cnf.is_satisfiable());
    }
}
