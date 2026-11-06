//! Ast: expose the parsed tree to Python alongside the dict materialisation.

use crate::decode::{materialize, number_to_python, Nodes};
use cfn_ast::node::{AstNode, FunctionForm, Span};
use cfn_ast::parser;
use pyo3::exceptions::{PyIndexError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyList;
use std::sync::Arc;

/// A position in a parsed tree, addressed by path from the root so that
/// handing out a child never copies a subtree.
#[pyclass(module = "cfnlint._cfn_lint_rs", name = "AstNode")]
pub(crate) struct PyAstNode {
    root: Arc<AstNode>,
    /// Entry index in an object, element index in an array, 0 for function args.
    path: Vec<usize>,
}

fn resolve<'a>(root: &'a AstNode, path: &[usize]) -> Option<&'a AstNode> {
    let mut node = root;
    for &step in path {
        node = match node {
            AstNode::Object(o) => &o.entries.get(step)?.value,
            AstNode::Array(a) => a.elements.get(step)?,
            AstNode::Function(f) if step == 0 => &f.args,
            _ => return None,
        };
    }
    Some(node)
}

fn kind_of(node: &AstNode) -> &'static str {
    match node {
        AstNode::Object(_) => "object",
        AstNode::Array(_) => "array",
        AstNode::String(_) => "string",
        AstNode::Number(_) => "number",
        AstNode::Bool(_) => "bool",
        AstNode::Null(_) => "null",
        AstNode::Function(_) => "function",
    }
}

fn span_tuple(span: Span) -> (u32, u32, u32, u32) {
    (
        span.start.line,
        span.start.column,
        span.end.line,
        span.end.column,
    )
}

impl PyAstNode {
    fn node(&self) -> PyResult<&AstNode> {
        resolve(&self.root, &self.path)
            .ok_or_else(|| PyValueError::new_err("this node is no longer reachable"))
    }

    fn descend(&self, step: usize) -> Self {
        let mut path = self.path.clone();
        path.push(step);
        Self {
            root: Arc::clone(&self.root),
            path,
        }
    }
}

#[pymethods]
impl PyAstNode {
    /// One of object, array, string, number, bool, null, function.
    #[getter]
    fn kind(&self) -> PyResult<&'static str> {
        Ok(kind_of(self.node()?))
    }

    /// Source span as (start_line, start_column, end_line, end_column).
    #[getter]
    fn span(&self) -> PyResult<(u32, u32, u32, u32)> {
        Ok(span_tuple(self.node()?.span()))
    }

    /// Entries in an object, elements in an array, 1 for a function, 0 otherwise.
    fn __len__(&self) -> PyResult<usize> {
        Ok(match self.node()? {
            AstNode::Object(o) => o.entries.len(),
            AstNode::Array(a) => a.elements.len(),
            AstNode::Function(_) => 1,
            _ => 0,
        })
    }

    /// Keys in source order, including duplicates.
    fn keys(&self) -> PyResult<Vec<String>> {
        match self.node()? {
            AstNode::Object(o) => Ok(o.entries.iter().map(|e| e.key.clone()).collect()),
            other => Err(PyTypeError::new_err(format!(
                "keys() needs an object, not {}",
                kind_of(other)
            ))),
        }
    }

    /// First value for a key, or None. Use child() to reach a duplicate.
    fn get(&self, key: &str) -> PyResult<Option<Self>> {
        match self.node()? {
            AstNode::Object(o) => Ok(o
                .entries
                .iter()
                .position(|e| e.key == key)
                .map(|i| self.descend(i))),
            other => Err(PyTypeError::new_err(format!(
                "get() needs an object, not {}",
                kind_of(other)
            ))),
        }
    }

    /// Child by position: an object entry's value, an array element, or a
    /// function's arguments at index 0.
    fn child(&self, index: usize) -> PyResult<Self> {
        let len = self.__len__()?;
        if index >= len {
            return Err(PyIndexError::new_err(format!(
                "index {index} out of range for {} of length {len}",
                kind_of(self.node()?)
            )));
        }
        Ok(self.descend(index))
    }

    /// (key, value) pairs in source order, including duplicates.
    fn items(&self) -> PyResult<Vec<(String, Self)>> {
        match self.node()? {
            AstNode::Object(o) => Ok(o
                .entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.key.clone(), self.descend(i)))
                .collect()),
            other => Err(PyTypeError::new_err(format!(
                "items() needs an object, not {}",
                kind_of(other)
            ))),
        }
    }

    /// Span of the nth key as written, which is where cfn-lint anchors errors.
    fn key_span(&self, index: usize) -> PyResult<(u32, u32, u32, u32)> {
        match self.node()? {
            AstNode::Object(o) => o
                .entries
                .get(index)
                .map(|e| span_tuple(e.key_span))
                .ok_or_else(|| PyIndexError::new_err(format!("no key at index {index}"))),
            other => Err(PyTypeError::new_err(format!(
                "key_span() needs an object, not {}",
                kind_of(other)
            ))),
        }
    }

    /// The scalar value. An integer is exact, however many digits it has.
    #[getter]
    fn value(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.node()? {
            AstNode::String(s) => Ok(s.value.clone().into_pyobject(py)?.into_any().unbind()),
            AstNode::Number(n) => Ok(number_to_python(py, n)?.unbind()),
            AstNode::Bool(b) => Ok(b
                .value
                .into_pyobject(py)
                .map(|b| b.to_owned())?
                .into_any()
                .unbind()),
            AstNode::Null(_) => Ok(py.None()),
            other => Err(PyTypeError::new_err(format!(
                "{} has no scalar value",
                kind_of(other)
            ))),
        }
    }

    /// Whether the source wrote an integer rather than a float. None when the
    /// node is not a number.
    #[getter]
    fn is_integer(&self) -> PyResult<Option<bool>> {
        Ok(match self.node()? {
            AstNode::Number(n) => Some(n.int_repr.is_some()),
            _ => None,
        })
    }

    /// Intrinsic name for a function node, else None.
    #[getter]
    fn function_name(&self) -> PyResult<Option<String>> {
        Ok(match self.node()? {
            AstNode::Function(f) => Some(f.name.clone()),
            _ => None,
        })
    }

    /// "shorthand" for `!Ref Foo`, "long" for `{"Ref": "Foo"}`, else None.
    #[getter]
    fn function_form(&self) -> PyResult<Option<&'static str>> {
        Ok(match self.node()? {
            AstNode::Function(f) => Some(match f.form {
                FunctionForm::Shorthand => "shorthand",
                FunctionForm::LongForm => "long",
            }),
            _ => None,
        })
    }

    /// Materialise this subtree as cfn-lint dict_node/list_node/str_node, so a
    /// caller can move to the AST one level at a time. String values follow the
    /// YAML decoder and carry marks, which the JSON decoder does not give them.
    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let nodes = Nodes::new(py, false)?;
        Ok(materialize(py, &nodes, self.node()?)?.unbind())
    }

    fn __repr__(&self) -> PyResult<String> {
        let node = self.node()?;
        let (sl, sc, _, _) = span_tuple(node.span());
        Ok(format!(
            "AstNode(kind={}, line={}, column={}, len={})",
            kind_of(node),
            sl,
            sc,
            self.__len__()?
        ))
    }
}

/// Parse into the AST without materialising Python objects. `is_json` picks the
/// parser; None auto-detects.
#[pyfunction]
#[pyo3(signature = (source, is_json=None))]
fn parse_ast(source: &str, is_json: Option<bool>) -> PyResult<PyAstNode> {
    let parsed = match is_json {
        Some(true) => parser::parse_json(source),
        Some(false) => parser::parse_yaml(source),
        None => parser::parse(source),
    };
    match parsed {
        Ok(ast) => Ok(PyAstNode {
            root: Arc::new(ast),
            path: Vec::new(),
        }),
        Err(e) => Err(PyValueError::new_err(format!("{e}"))),
    }
}

/// One alias use: its name, its template path, and its start and end positions.
type AliasRecord = (String, Py<PyAny>, (u32, u32), (u32, u32));

/// Aliases used in the source, as (name, path, start, end), for W1101.
#[pyfunction]
#[pyo3(signature = (source, is_json=None))]
fn parse_aliases(
    py: Python<'_>,
    source: &str,
    is_json: Option<bool>,
) -> PyResult<Vec<AliasRecord>> {
    let aliases = match is_json {
        Some(true) => Vec::new(),
        Some(false) => {
            parser::parse_yaml_with_aliases(source)
                .map_err(|e| PyValueError::new_err(format!("{e}")))?
                .1
        }
        None => {
            parser::parse_with_aliases(source)
                .map_err(|e| PyValueError::new_err(format!("{e}")))?
                .1
        }
    };
    aliases
        .into_iter()
        .map(|a| {
            let path = PyList::empty(py);
            for seg in &a.path {
                match seg {
                    parser::PathSeg::Key(k) => path.append(k)?,
                    parser::PathSeg::Index(i) => path.append(i)?,
                }
            }
            Ok((
                a.name,
                path.into_any().unbind(),
                (a.span.start.line, a.span.start.column),
                (a.span.end.line, a.span.end.column),
            ))
        })
        .collect()
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(parse_ast, m)?)?;
    m.add_function(wrap_pyfunction!(parse_aliases, m)?)?;
    m.add_class::<PyAstNode>()?;
    Ok(())
}
