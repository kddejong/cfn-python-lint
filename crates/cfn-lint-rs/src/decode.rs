//! Decode: materialise a cfn-ast tree into cfn-lint's dict_node/list_node/str_node.
//!
//! Calls the existing Python classes rather than `#[pyclass(extends=PyDict)]`,
//! which does not compile under abi3 (pyo3 #1344).

use cfn_ast::node::{AstNode, FunctionForm, ObjectEntry, Position, Span};
use cfn_ast::parser;
use pyo3::create_exception;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

/// Cached handles to the Python classes the tree is built from.
pub(crate) struct Nodes<'py> {
    /// cfn_json wraps only mapping keys, so a JSON string value is a plain str.
    json: bool,
    dict_node: Bound<'py, PyAny>,
    yaml_alias: Bound<'py, PyAny>,
    list_node: Bound<'py, PyAny>,
    str_node: Bound<'py, PyAny>,
    mark: Bound<'py, PyAny>,
}

impl<'py> Nodes<'py> {
    pub(crate) fn new(py: Python<'py>, json: bool) -> PyResult<Self> {
        let node = py.import("cfnlint.decode.node")?;
        let mark = py.import("cfnlint.decode.mark")?;
        Ok(Self {
            json,
            dict_node: node.getattr("dict_node")?,
            yaml_alias: py.import("cfnlint.decode.cfn_yaml")?.getattr("YamlAlias")?,
            list_node: node.getattr("list_node")?,
            str_node: node.getattr("str_node")?,
            mark: mark.getattr("Mark")?,
        })
    }

    /// Positions are 0-based on both sides (PyYAML marks and cfn-ast Position).
    fn mark(&self, p: Position) -> PyResult<Bound<'py, PyAny>> {
        self.mark.call1((p.line, p.column))
    }

    fn marks(&self, s: Span) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
        Ok((self.mark(s.start)?, self.mark(s.end)?))
    }
}

/// A number as Python sees it: an integer built from its digits, because a
/// Python int has no width limit, or the float that was written.
pub(crate) fn number_to_python<'py>(
    py: Python<'py>,
    num: &cfn_ast::node::NumberNode,
) -> PyResult<Bound<'py, PyAny>> {
    let Some(repr) = &num.int_repr else {
        return Ok(num.value.into_pyobject(py)?.into_any());
    };
    let value = py
        .import("builtins")?
        .getattr("int")?
        .call1((repr.digits.as_str(), repr.radix))?;
    if repr.negative {
        value.neg()
    } else {
        Ok(value)
    }
}

pub(crate) fn materialize<'py>(
    py: Python<'py>,
    n: &Nodes<'py>,
    node: &AstNode,
) -> PyResult<Bound<'py, PyAny>> {
    match node {
        AstNode::Object(o) => {
            let inner = PyDict::new(py);
            for e in &o.entries {
                let key = match &e.key_node {
                    // construct_yaml_map wraps a string key, and leaves any
                    // other scalar its own type with no marks. The type is
                    // load-bearing: CloudFormation rejects a non-string
                    // mapping key, and a rule catches it by the key failing a
                    // string pattern, which a stringified key would pass.
                    AstNode::String(_) => {
                        let (ks, ke) = n.marks(e.key_span)?;
                        n.str_node.call1((e.key.as_str(), ks, ke))?
                    }
                    AstNode::Null(_) => {
                        // Python's repr, not Rust's: a str reprs with single
                        // quotes where Rust's Debug uses double
                        let shown = e.key.as_str().into_pyobject(py)?.repr()?;
                        return Err(MappingKeyError::new_err((
                            format!(
                                "Null key {} not supported (line {})",
                                shown,
                                e.key_span.start.line + 1
                            ),
                            e.key_span.start.line,
                            e.key_span.start.column,
                        )));
                    }
                    other => materialize(py, n, other)?,
                };
                let value = materialize(py, n, &e.value)?;
                if let Err(err) = inner.set_item(&key, value) {
                    if !err.is_instance_of::<PyTypeError>(py) {
                        return Err(err);
                    }
                    // a dict or list as a key, which PyYAML reports at the key
                    return Err(MappingKeyError::new_err((
                        format!(
                            "Unhashable type \"{}\" (line {})",
                            key.str()?,
                            e.key_span.start.line + 1
                        ),
                        e.key_span.start.line,
                        e.key_span.start.column,
                    )));
                }
            }
            let (s, e) = n.marks(o.span)?;
            n.dict_node.call1((inner, s, e, o.using_merge))
        }
        AstNode::Array(a) => {
            let items = PyList::empty(py);
            for v in &a.elements {
                items.append(materialize(py, n, v)?)?;
            }
            let (s, e) = n.marks(a.span)?;
            n.list_node.call1((items, s, e))
        }
        AstNode::String(sn) => {
            if n.json {
                // py_scanstring returns a plain str, so a value carries no marks
                return Ok(sn.value.as_str().into_pyobject(py)?.into_any());
            }
            let (s, e) = n.marks(sn.span)?;
            n.str_node.call1((sn.value.as_str(), s, e))
        }
        // Numbers, bools and null carry no marks today -- matching, for now, so
        // the differential test isolates real differences.
        AstNode::Number(num) => number_to_python(py, num),
        AstNode::Bool(b) => Ok(b
            .value
            .into_pyobject(py)
            .map_err(|e| PyValueError::new_err(e.to_string()))?
            .to_owned()
            .into_any()),
        AstNode::Null(_) => Ok(py.None().into_bound(py)),
        AstNode::Function(f) => {
            let inner = PyDict::new(py);
            let (s, e) = n.marks(f.span)?;
            match f.form {
                // construct_yaml_map: str_node key, value constructed normally
                FunctionForm::LongForm => {
                    let (ks, ke) = n.marks(f.key_span.unwrap_or(f.span))?;
                    let key = n.str_node.call1((f.name.as_str(), ks, ke))?;
                    inner.set_item(key, materialize(py, n, &f.args)?)?;
                }
                // multi_constructor: plain str key, plain container args
                FunctionForm::Shorthand => {
                    let v = shorthand_args(py, n, &f.name, &f.args, f.span)?;
                    inner.set_item(f.name.as_str(), v)?;
                }
            }
            n.dict_node.call1((inner, s, e))
        }
    }
}

/// Shorthand args mirror multi_constructor: the container is plain, its
/// children are fully constructed nodes.
fn shorthand_args<'py>(
    py: Python<'py>,
    n: &Nodes<'py>,
    name: &str,
    args: &AstNode,
    span: Span,
) -> PyResult<Bound<'py, PyAny>> {
    // construct_getatt: "a.b" -> list_node(["a", "b"])
    if name == "Fn::GetAtt" {
        if let AstNode::String(sn) = args {
            let items = PyList::empty(py);
            for part in sn.value.splitn(2, '.') {
                items.append(part)?;
            }
            // construct_getatt marks it with the tagged node's own span, which
            // starts at the tag rather than at the scalar after it
            let (vs, ve) = n.marks(span)?;
            return n.list_node.call1((items, vs, ve));
        }
        // construct_getatt keeps a flow sequence a list_node, marked with the
        // tagged node's span
        if let AstNode::Array(a) = args {
            let items = PyList::empty(py);
            for v in &a.elements {
                items.append(materialize(py, n, v)?)?;
            }
            let (vs, ve) = n.marks(span)?;
            return n.list_node.call1((items, vs, ve));
        }
    }
    match args {
        // construct_scalar -> plain str
        AstNode::String(sn) => Ok(sn.value.as_str().into_pyobject(py)?.into_any()),
        // construct_sequence(deep=True) -> plain list
        AstNode::Array(a) => {
            let items = PyList::empty(py);
            for v in &a.elements {
                items.append(materialize(py, n, v)?)?;
            }
            Ok(items.into_any())
        }
        // construct_mapping(deep=True) -> plain dict
        AstNode::Object(o) => {
            let d = PyDict::new(py);
            for en in &o.entries {
                let (ks, ke) = n.marks(en.key_span)?;
                let key = n.str_node.call1((en.key.as_str(), ks, ke))?;
                d.set_item(key, materialize(py, n, &en.value)?)?;
            }
            Ok(d.into_any())
        }
        // a single-key mapping is parsed as a long-form function, but the
        // tagged mapping is still a plain dict with marked keys
        AstNode::Function(f) if f.form == FunctionForm::LongForm => {
            let d = PyDict::new(py);
            let (ks, ke) = n.marks(f.key_span.unwrap_or(f.span))?;
            let key = n.str_node.call1((f.name.as_str(), ks, ke))?;
            d.set_item(key, materialize(py, n, &f.args)?)?;
            Ok(d.into_any())
        }
        other => materialize(py, n, other),
    }
}

impl<'py> Nodes<'py> {
    fn alias_list(
        &self,
        py: Python<'py>,
        aliases: &[parser::YamlAliasUse],
    ) -> PyResult<Vec<Py<PyAny>>> {
        aliases
            .iter()
            .map(|a| {
                let path = PyList::empty(py);
                for seg in &a.path {
                    match seg {
                        parser::PathSeg::Key(k) => path.append(k)?,
                        parser::PathSeg::Index(i) => path.append(i)?,
                    }
                }
                let (s, e) = self.marks(a.span)?;
                Ok(self
                    .yaml_alias
                    .call1((a.name.as_str(), path, s, e))?
                    .unbind())
            })
            .collect()
    }
}

/// Parse and materialise. `is_json` picks the parser; None auto-detects.
#[pyfunction]
#[pyo3(signature = (source, is_json=None))]
fn parse(py: Python<'_>, source: &str, is_json: Option<bool>) -> PyResult<Py<PyAny>> {
    let json = is_json.unwrap_or_else(|| {
        let trimmed = source.trim_start();
        trimmed.starts_with('{') || trimmed.starts_with('[')
    });
    let parsed = if json {
        parser::parse_json(source).map(|ast| (ast, Vec::new()))
    } else {
        parser::parse_yaml_with_aliases(source)
    };
    let nodes = Nodes::new(py, json)?;

    let (ast, aliases) = match parsed {
        Ok(parsed) => parsed,
        // cfn_yaml.load returns dict_node({}) for an empty or comments-only file
        Err(parser::ParseError::EmptyDocument) => {
            let (s, e) = nodes.marks(Span::default())?;
            let empty = nodes.dict_node.call1((PyDict::new(py), s, e))?;
            return Ok(empty.unbind());
        }
        Err(e) => return Err(parse_err(e)),
    };
    let out = materialize(py, &nodes, &ast)?;
    // CloudFormation rejects aliases, so W1101 needs where each one was used
    if !aliases.is_empty() && out.is_instance_of::<PyDict>() {
        out.setattr("yaml_aliases", nodes.alias_list(py, &aliases)?)?;
    }
    Ok(out.unbind())
}

create_exception!(
    _cfn_lint_rs,
    YamlParseError,
    PyValueError,
    "A YAML scan or parse failure, as (problem, line, column), both 0-based."
);

create_exception!(
    _cfn_lint_rs,
    InvalidCharacterError,
    PyValueError,
    "A character YAML does not allow, as (message, code point)."
);

create_exception!(
    _cfn_lint_rs,
    TemplateTooLargeError,
    PyValueError,
    "A template too large to resolve, as (message,). Carries no position."
);

create_exception!(
    _cfn_lint_rs,
    MappingKeyError,
    PyValueError,
    "A mapping key cfn-lint rejects, as (message, line, column), both 0-based."
);

/// A parse failure as the Python exception cfn-lint handles. A scan or parse
/// error carries its position so the caller can mark it; everything else is a
/// plain ValueError.
fn parse_err(e: parser::ParseError) -> PyErr {
    match e {
        parser::ParseError::Yaml {
            problem,
            line,
            column,
        } => YamlParseError::new_err((problem, line, column)),
        e @ parser::ParseError::InvalidCharacter { character, .. } => {
            InvalidCharacterError::new_err((format!("{e}"), character))
        }
        e @ parser::ParseError::AliasExpansionTooLarge(_) => {
            TemplateTooLargeError::new_err(format!("{e}"))
        }
        // PyYAML's composer error reached the user as a template that could not
        // be parsed, at the start of the file
        e @ parser::ParseError::MultipleDocuments { .. } => {
            MappingKeyError::new_err((format!("Template could not be parsed: {e}"), 0u32, 0u32))
        }
        other => PyValueError::new_err(format!("{other}")),
    }
}

/// Key, the mark of the key's first occurrence, and the mark of this one.
type DuplicateRecord = (Py<PyAny>, (u32, u32), (u32, u32));

/// A key's identity for duplicate comparison. PyYAML compares CONSTRUCTED
/// keys, so the kind is part of it and `1` never collides with `"1"`. Python's
/// cross-type numeric equality (1 == 1.0 == True) is deliberately not
/// reproduced: a template with those as sibling keys is vanishingly rare, and
/// missing it reports one error too few rather than one too many.
fn key_identity(entry: &ObjectEntry) -> (u8, &str) {
    let kind = match &entry.key_node {
        AstNode::String(_) => 0u8,
        AstNode::Number(_) => 1,
        AstNode::Bool(_) => 2,
        AstNode::Null(_) => 3,
        AstNode::Function(_) => 4,
        AstNode::Object(_) => 5,
        AstNode::Array(_) => 6,
    };
    (kind, entry.key.as_str())
}

/// A key as a plain Python scalar, so the caller's message renders it the way
/// PyYAML's did. Keys carry no marks here; only the message needs the value.
fn key_to_py(py: Python<'_>, node: &AstNode) -> PyResult<Py<PyAny>> {
    Ok(match node {
        AstNode::String(s) => s.value.clone().into_pyobject(py)?.into_any().unbind(),
        AstNode::Bool(b) => b.value.into_pyobject(py)?.to_owned().into_any().unbind(),
        AstNode::Number(n) => number_to_python(py, n)?.unbind(),
        other => format!("{other:?}").into_pyobject(py)?.into_any().unbind(),
    })
}

/// Duplicate keys of the first mapping to FINISH, in PyYAML's construction
/// order: children before their parent, earlier siblings first. PyYAML's
/// constructor raises as soon as it completes a mapping holding duplicates, so
/// only one level is ever reported however many the document has.
///
/// Each item is the repeat entry and the mark of that key's first occurrence.
pub(crate) fn duplicate_entries(node: &AstNode) -> Vec<(&ObjectEntry, Position)> {
    match node {
        AstNode::Object(obj) => {
            // PyYAML constructs each pair's key then its value, in order
            for entry in &obj.entries {
                let found = duplicate_entries(&entry.key_node);
                if !found.is_empty() {
                    return found;
                }
                let found = duplicate_entries(&entry.value);
                if !found.is_empty() {
                    return found;
                }
            }
            // a merge key legitimately repeats what it splices in
            if obj.using_merge {
                return Vec::new();
            }
            let mut first: Vec<((u8, &str), Position)> = Vec::new();
            let mut repeats = Vec::new();
            for entry in &obj.entries {
                let id = key_identity(entry);
                match first.iter().find(|(seen, _)| *seen == id) {
                    Some((_, origin)) => repeats.push((entry, *origin)),
                    None => first.push((id, entry.key_span.start)),
                }
            }
            repeats
        }
        AstNode::Array(arr) => {
            for item in &arr.elements {
                let found = duplicate_entries(item);
                if !found.is_empty() {
                    return found;
                }
            }
            Vec::new()
        }
        AstNode::Function(f) => duplicate_entries(&f.args),
        _ => Vec::new(),
    }
}

/// Duplicate keys in the source, as (key, first occurrence, this occurrence).
/// Empty when there are none, which is the overwhelmingly common case.
#[pyfunction]
#[pyo3(signature = (source, is_json=None))]
fn parse_duplicates(
    py: Python<'_>,
    source: &str,
    is_json: Option<bool>,
) -> PyResult<Vec<DuplicateRecord>> {
    let json = is_json.unwrap_or_else(|| {
        let trimmed = source.trim_start();
        trimmed.starts_with('{') || trimmed.starts_with('[')
    });
    let ast = if json {
        parser::parse_json(source)
    } else {
        parser::parse_yaml_with_aliases(source).map(|(ast, _)| ast)
    };
    let ast = match ast {
        Ok(ast) => ast,
        Err(parser::ParseError::EmptyDocument) => return Ok(Vec::new()),
        Err(e) => return Err(parse_err(e)),
    };
    duplicate_entries(&ast)
        .into_iter()
        .map(|(entry, origin)| {
            Ok((
                key_to_py(py, &entry.key_node)?,
                (origin.line, origin.column),
                (entry.key_span.start.line, entry.key_span.start.column),
            ))
        })
        .collect()
}

/// Parse only, discarding the tree. Isolates parse cost from the cost of
/// materializing Python objects.
#[pyfunction]
#[pyo3(signature = (source, is_json=None))]
fn parse_only(source: &str, is_json: Option<bool>) -> PyResult<usize> {
    let parsed = match is_json {
        Some(true) => parser::parse_json(source),
        Some(false) => parser::parse_yaml(source),
        None => parser::parse(source),
    };
    match parsed {
        Ok(ast) => Ok(count(&ast)),
        Err(parser::ParseError::EmptyDocument) => Ok(0),
        Err(e) => Err(parse_err(e)),
    }
}

fn count(n: &AstNode) -> usize {
    match n {
        AstNode::Object(o) => 1 + o.entries.iter().map(|e| 1 + count(&e.value)).sum::<usize>(),
        AstNode::Array(a) => 1 + a.elements.iter().map(count).sum::<usize>(),
        AstNode::Function(f) => 1 + count(&f.args),
        _ => 1,
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_function(wrap_pyfunction!(parse_only, m)?)?;
    m.add_function(wrap_pyfunction!(parse_duplicates, m)?)?;
    m.add("MAX_EXPANDED_NODES", parser::MAX_EXPANDED_NODES)?;
    m.add("YamlParseError", m.py().get_type::<YamlParseError>())?;
    m.add(
        "InvalidCharacterError",
        m.py().get_type::<InvalidCharacterError>(),
    )?;
    m.add("MappingKeyError", m.py().get_type::<MappingKeyError>())?;
    m.add(
        "TemplateTooLargeError",
        m.py().get_type::<TemplateTooLargeError>(),
    )?;
    Ok(())
}

#[cfg(test)]
mod duplicate_tests {
    use super::duplicate_entries;
    use cfn_ast::parser;

    /// (key, first occurrence line, repeat line), all 0-based as the AST holds them
    fn dups(src: &str) -> Vec<(String, u32, u32)> {
        let ast = parser::parse_yaml_with_aliases(src).expect("parses").0;
        duplicate_entries(&ast)
            .into_iter()
            .map(|(e, origin)| (e.key.clone(), origin.line, e.key_span.start.line))
            .collect()
    }

    #[test]
    fn a_clean_mapping_has_none() {
        assert!(dups("A: 1\nB: 2\n").is_empty());
    }

    #[test]
    fn a_repeat_reports_both_marks() {
        assert_eq!(dups("A: 1\nA: 2\n"), vec![("A".to_string(), 0, 1)]);
    }

    #[test]
    fn every_repeat_after_the_first_points_at_the_same_origin() {
        assert_eq!(
            dups("A: 1\nA: 2\nA: 3\n"),
            vec![("A".to_string(), 0, 1), ("A".to_string(), 0, 2)]
        );
    }

    #[test]
    fn the_innermost_mapping_finishes_first() {
        // PyYAML raises on the first mapping it completes, so the inner
        // duplicate is reported and the outer one is never reached
        assert_eq!(
            dups("R:\n  A:\n    K: 1\n    K: 2\n  A: 3\n"),
            vec![("K".to_string(), 2, 3)]
        );
    }

    #[test]
    fn a_merge_key_is_not_a_duplicate() {
        assert!(dups("b: &b\n  X: 1\nu:\n  <<: *b\n  X: 2\n").is_empty());
    }

    #[test]
    fn keys_of_different_kinds_do_not_collide() {
        // PyYAML compares constructed keys, where 1 != "1"
        assert!(dups("m:\n  1: a\n  '1': b\n").is_empty());
    }

    #[test]
    fn a_duplicate_inside_a_sequence_item_is_found() {
        assert_eq!(
            dups("L:\n  - K: 1\n    K: 2\n"),
            vec![("K".to_string(), 1, 2)]
        );
    }

    #[test]
    fn two_distinct_duplicated_keys_both_report() {
        assert_eq!(
            dups("A: 1\nB: 2\nA: 3\nB: 4\n"),
            vec![("A".to_string(), 0, 2), ("B".to_string(), 1, 3)]
        );
    }
}
