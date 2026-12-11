use crate::node::*;
use std::collections::HashMap;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ParseError {
    /// A scan or parse failure, with the position cfn-lint marks it at.
    #[error("{problem} at line {} column {}", line + 1, column + 1)]
    Yaml {
        problem: String,
        line: u32,
        column: u32,
    },
    /// More than one document: PyYAML's composer rejected the stream, quoting
    /// the first document's root and the start of the second.
    #[error(
        "expected a single document in the stream\n  in \"<unicode string>\", line {}, column {}\n\
         but found another document\n  in \"<unicode string>\", line {}, column {}",
        first.line + 1, first.column + 1, second.line + 1, second.column + 1
    )]
    MultipleDocuments { first: Position, second: Position },
    /// A character PyYAML's reader refuses, before any scanning.
    #[error(
        "unacceptable character #x{character:04x}: control characters are not allowed\n  \
         in \"<unicode string>\", position {position}"
    )]
    InvalidCharacter { character: u32, position: usize },
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("empty document")]
    EmptyDocument,
    #[error(
        "Template resolves to more than {0} nodes once YAML aliases are expanded; \
         this is not supported and may indicate YAML alias amplification"
    )]
    AliasExpansionTooLarge(usize),
}

/// CloudFormation rejects YAML aliases, but the AWS CLI "package" command and
/// SAM resolve them client-side, so we resolve them too. Nested aliases can
/// amplify a tiny document exponentially, so cap what an alias may expand to.
pub const MAX_EXPANDED_NODES: usize = 250_000;

/// The YAML merge key.
const MERGE_KEY: &str = "<<";

/// One step of the path to a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSeg {
    Key(String),
    Index(usize),
}

/// Where an alias was used in the source. The resolved tree cannot tell an
/// aliased value from a literal one, so this is recorded while parsing.
#[derive(Debug, Clone)]
pub struct YamlAliasUse {
    pub name: String,
    pub path: Vec<PathSeg>,
    pub span: Span,
}

/// Collect the entries a merge key splices in. A sequence of sources is
/// spliced in reverse, so an earlier source wins over a later one.
fn collect_merge(value: &AstNode, out: &mut Vec<ObjectEntry>) {
    match value {
        AstNode::Object(o) => out.extend(o.entries.iter().cloned()),
        AstNode::Array(a) => {
            for item in a.elements.iter().rev() {
                collect_merge(item, out);
            }
        }
        _ => {}
    }
}

/// Apply YAML merge keys, matching PyYAML: spliced entries are placed before
/// the explicit ones, so an explicit key wins.
fn apply_merge_keys(node: &mut AstNode) {
    let AstNode::Object(obj) = node else { return };
    if !obj.entries.iter().any(|e| e.key == MERGE_KEY) {
        return;
    }
    let mut entries: Vec<ObjectEntry> = Vec::new();
    let mut explicit: Vec<ObjectEntry> = Vec::new();
    for entry in obj.entries.drain(..) {
        if entry.key == MERGE_KEY {
            collect_merge(&entry.value, &mut entries);
        } else {
            explicit.push(entry);
        }
    }
    entries.append(&mut explicit);
    obj.entries = entries;
    obj.using_merge = true;
}

/// Count a node and its descendants, counting mapping values but not keys.
fn count_nodes(node: &AstNode) -> usize {
    match node {
        AstNode::Object(o) => {
            1 + o
                .entries
                .iter()
                .map(|e| count_nodes(&e.value))
                .sum::<usize>()
        }
        AstNode::Array(a) => 1 + a.elements.iter().map(count_nodes).sum::<usize>(),
        AstNode::Function(f) => 1 + count_nodes(&f.args),
        _ => 1,
    }
}

const CFN_FUNCTIONS: &[&str] = &[
    "Ref",
    "Fn::Base64",
    "Fn::Cidr",
    "Fn::Equals",
    "Fn::And",
    "Fn::Or",
    "Fn::Not",
    "Fn::FindInMap",
    "Fn::GetAtt",
    "Fn::GetAZs",
    "Fn::GetStackOutput",
    "Fn::If",
    "Fn::ImportValue",
    "Fn::Join",
    "Fn::Length",
    "Fn::Select",
    "Fn::Split",
    "Fn::Sub",
    "Fn::ToJsonString",
    "Fn::Transform",
    "Fn::ForEach",
    "Condition",
];

fn resolve_yaml11_bool(value: &str) -> Option<bool> {
    match value {
        "yes" | "Yes" | "YES" | "on" | "On" | "ON" => Some(true),
        "no" | "No" | "NO" | "off" | "Off" | "OFF" => Some(false),
        _ => None,
    }
}

/// Byte offset → line/column converter for JSON spans.
struct LineIndex<'a> {
    line_starts: Vec<usize>,
    text: &'a str,
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self {
            line_starts: starts,
            text,
        }
    }

    fn position(&self, offset: usize) -> Position {
        let line = self
            .line_starts
            .partition_point(|&s| s <= offset)
            .saturating_sub(1);
        let col = offset - self.line_starts[line];
        Position {
            line: line as u32,
            column: col as u32,
        }
    }

    fn span(&self, range: std::ops::Range<usize>) -> Span {
        Span {
            start: self.position(range.start),
            end: self.position(range.end),
        }
    }
}

// ── YAML parsing via yaml-rust2 ──

use crate::yaml::parser::{Event, MarkedEventReceiver, Parser, Tag};
use crate::yaml::scanner::{Marker, TScalarStyle};

fn marker_to_pos(m: Marker) -> Position {
    Position {
        line: m.line().saturating_sub(1) as u32, // yaml-rust2 lines are 1-based
        column: m.col() as u32,                  // yaml-rust2 columns are 0-based
    }
}

/// Tags PyYAML leaves without the "Fn::" prefix.
const UNCONVERTED_SUFFIXES: &[&str] = &["Ref", "Condition"];
const FN_PREFIX: &str = "Fn::";

/// Where a tagged node's span starts: the tag itself when the tag makes it a
/// function, otherwise the node's own mark.
fn tag_mark(tag: &Option<Tag>, is_function: bool, fallback: Marker) -> Marker {
    match tag {
        Some(t) if is_function => t.mark,
        _ => fallback,
    }
}

/// The handle a YAML type tag resolves to. "!!str" and friends arrive with
/// this handle and name the type the scalar must take.
const YAML_TYPE_HANDLE: &str = "tag:yaml.org,2002:";

/// The values PyYAML's bool constructor accepts, which it looks up lowercased
/// and so is laxer than the implicit resolver.
fn tagged_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" | "on" => Some(true),
        "no" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// PyYAML's float constructor, which is laxer than the implicit resolver:
/// it cleans the scalar and hands it to float(), so a tagged "1e3" is a
/// number even though a plain one is a string.
fn tagged_float(value: &str) -> Option<f64> {
    let cleaned = value.replace('_', "").to_ascii_lowercase();
    let (negative, body, _) = split_sign(&cleaned);
    let magnitude = match body {
        ".inf" => f64::INFINITY,
        ".nan" => return Some(f64::NAN),
        _ if body.contains(':') => {
            let (sexa, frac) = body.split_once('.').unwrap_or((body, ""));
            let whole = sexagesimal(sexa, true)? as f64;
            let frac: f64 = if frac.is_empty() {
                0.0
            } else {
                format!("0.{}", digits_in(frac, 10)?).parse().ok()?
            };
            whole + frac
        }
        _ => body.parse().ok()?,
    };
    Some(if negative { -magnitude } else { magnitude })
}

/// Coerce a scalar to an explicitly tagged type the way PyYAML's constructors
/// do. None means the tag is not a scalar type and the node already has the
/// right shape; Err names a value the type cannot take, which PyYAML raises on.
fn coerce_type_tag(suffix: &str, value: &str, span: Span) -> Option<Result<AstNode, String>> {
    let node = match suffix {
        "str" => AstNode::String(StringNode {
            value: value.to_string(),
            span,
        }),
        // a null tag discards the value entirely, even a non-empty one
        "null" => AstNode::Null(NullNode { span }),
        "bool" => match tagged_bool(value) {
            Some(value) => AstNode::Bool(BoolNode { value, span }),
            None => return Some(Err(format!("invalid boolean value {value:?}"))),
        },
        "int" => match resolve_yaml11_int(value) {
            Some(repr) => {
                let magnitude = int_magnitude_as_f64(&repr.digits, repr.radix);
                AstNode::Number(NumberNode {
                    value: if repr.negative { -magnitude } else { magnitude },
                    span,
                    int_repr: Some(repr),
                })
            }
            None => return Some(Err(format!("invalid integer value {value:?}"))),
        },
        "float" => match tagged_float(value) {
            Some(value) => AstNode::Number(NumberNode {
                value,
                span,
                int_repr: None,
            }),
            None => return Some(Err(format!("invalid float value {value:?}"))),
        },
        // seq and map already decode to the shape their tag names
        _ => return None,
    };
    Some(Ok(node))
}

/// Resolve a shorthand tag the way PyYAML's multi-constructor for the "!"
/// handle does: any `!Foo` is `Fn::Foo`, bar the two written without a prefix.
/// An allowlist would silently drop both a Rules-section function and a
/// misspelled one, and cfn-lint reports the misspelling.
fn resolve_tag(tag: &Tag) -> Option<String> {
    // "!!str" resolves to a YAML type and a lone "!" is a non-specific tag;
    // only the local "!" handle introduces a function
    if tag.handle != "!" || tag.suffix.is_empty() {
        return None;
    }
    if UNCONVERTED_SUFFIXES.contains(&tag.suffix.as_str()) {
        return Some(tag.suffix.clone());
    }
    Some(format!("{FN_PREFIX}{}", tag.suffix))
}

/// Pending key info while parsing a YAML mapping.
struct PendingKey {
    key_node: AstNode,
    key: String,
    key_span: Span,
}

/// Custom YAML loader that tracks positions via MarkedEventReceiver.
struct CfnYamlLoader {
    doc_stack: Vec<(AstNode, Option<String>)>,
    pending_key_stack: Vec<Option<PendingKey>>,
    mark_stack: Vec<Marker>,
    result: Option<AstNode>,
    /// Completed anchored nodes with their node counts, keyed by anchor id.
    anchors: HashMap<usize, (AstNode, usize)>,
    /// Anchor id of each open collection, parallel to the mark stack.
    anchor_stack: Vec<usize>,
    alias_uses: Vec<(usize, Position, Vec<PathSeg>)>,
    expanded_nodes: usize,
    expansion_exceeded: bool,
    scalar_error: Option<(String, Position)>,
    /// Root of the first document and start of the second, when there is one.
    first_root: Option<Position>,
    second_doc: Option<Position>,
    documents: usize,
}

impl CfnYamlLoader {
    fn new() -> Self {
        Self {
            doc_stack: Vec::new(),
            pending_key_stack: Vec::new(),
            mark_stack: Vec::new(),
            result: None,
            anchors: HashMap::new(),
            anchor_stack: Vec::new(),
            alias_uses: Vec::new(),
            expanded_nodes: 0,
            expansion_exceeded: false,
            scalar_error: None,
            first_root: None,
            second_doc: None,
            documents: 0,
        }
    }

    /// Record a completed node so later aliases can resolve to it.
    fn register_anchor(&mut self, id: usize, node: &AstNode) {
        if id != 0 {
            self.anchors.insert(id, (node.clone(), count_nodes(node)));
        }
    }

    /// Path to the position currently being filled.
    fn current_path(&self) -> Vec<PathSeg> {
        let mut path = Vec::new();
        let mut pk = 0usize;
        for (node, _) in &self.doc_stack {
            match node {
                AstNode::Object(_) => {
                    if let Some(Some(key)) = self.pending_key_stack.get(pk) {
                        // a merge key's entries are spliced into its parent, so
                        // it is absent from the materialised document and a path
                        // through it could not be navigated. End at the parent.
                        if key.key == MERGE_KEY {
                            break;
                        }
                        path.push(PathSeg::Key(key.key.clone()));
                    }
                    pk += 1;
                }
                AstNode::Array(arr) => path.push(PathSeg::Index(arr.elements.len())),
                _ => {}
            }
        }
        path
    }

    fn insert_node(&mut self, node: AstNode) {
        if self.doc_stack.is_empty() {
            self.doc_stack.push((node, None));
            return;
        }

        let parent = self.doc_stack.last_mut().unwrap();
        match &mut parent.0 {
            AstNode::Array(arr) => arr.elements.push(node),
            AstNode::Object(obj) => {
                let pending = self.pending_key_stack.last_mut().unwrap();
                if pending.is_none() {
                    // This node is a key — record it. Use the node's own span
                    // rather than recomputing from value.len(), which drops
                    // quote delimiters and cannot span lines.
                    let key_span = node.span();
                    let key = match &node {
                        AstNode::String(s) => s.value.clone(),
                        other => format!("{}", other),
                    };
                    *pending = Some(PendingKey {
                        key_node: node,
                        key,
                        key_span,
                    });
                } else {
                    // This node is a value — create entry
                    let pk = pending.take().unwrap();
                    obj.entries.push(ObjectEntry {
                        key_node: pk.key_node,
                        key: pk.key,
                        value: node,
                        key_span: pk.key_span,
                    });
                }
            }
            _ => {}
        }
    }
}

impl MarkedEventReceiver for CfnYamlLoader {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        match ev {
            Event::Nothing | Event::StreamStart | Event::StreamEnd => {}
            Event::DocumentStart => {
                self.documents += 1;
                if self.documents == 2 {
                    self.second_doc = Some(marker_to_pos(mark));
                }
            }
            Event::DocumentEnd => {
                if let Some((node, _)) = self.doc_stack.pop() {
                    if self.first_root.is_none() {
                        self.first_root = Some(node.span().start);
                    }
                    self.result = Some(node);
                }
            }
            Event::SequenceStart(anchor_id, tag) => {
                let func_name = tag.as_ref().and_then(resolve_tag);
                // a tagged node's span starts at the tag, not at the "[" or
                // the first entry, and only the tag's own mark can say where
                let span_mark = tag_mark(&tag, func_name.is_some(), mark);
                self.doc_stack.push((
                    AstNode::Array(ArrayNode {
                        elements: Vec::new(),
                        span: Span {
                            start: marker_to_pos(mark),
                            end: Position::default(),
                        },
                    }),
                    func_name,
                ));
                self.mark_stack.push(span_mark);
                self.anchor_stack.push(anchor_id);
            }
            Event::SequenceEnd => {
                let start_mark = self.mark_stack.pop().unwrap_or(mark);
                let anchor_id = self.anchor_stack.pop().unwrap_or(0);
                let (mut node, func_name) = self.doc_stack.pop().unwrap();
                // Update end position
                if let AstNode::Array(arr) = &mut node {
                    arr.span.end = marker_to_pos(mark);
                }
                // Wrap in function if tagged
                let node = if let Some(name) = func_name {
                    AstNode::Function(FunctionNode {
                        name,
                        args: Box::new(node),
                        span: Span {
                            start: marker_to_pos(start_mark),
                            end: marker_to_pos(mark),
                        },
                        form: FunctionForm::Shorthand,
                        key_span: None,
                    })
                } else {
                    node
                };
                self.register_anchor(anchor_id, &node);
                self.insert_node(node);
            }
            Event::MappingStart(anchor_id, tag) => {
                let func_name = tag.as_ref().and_then(resolve_tag);
                let span_mark = tag_mark(&tag, func_name.is_some(), mark);
                self.doc_stack.push((
                    AstNode::Object(ObjectNode {
                        entries: Vec::new(),
                        span: Span {
                            start: marker_to_pos(mark),
                            end: Position::default(),
                        },
                        using_merge: false,
                    }),
                    func_name,
                ));
                self.pending_key_stack.push(None);
                self.mark_stack.push(span_mark);
                self.anchor_stack.push(anchor_id);
            }
            Event::MappingEnd => {
                let start_mark = self.mark_stack.pop().unwrap_or(mark);
                let anchor_id = self.anchor_stack.pop().unwrap_or(0);
                self.pending_key_stack.pop();
                let (mut node, func_name) = self.doc_stack.pop().unwrap();
                apply_merge_keys(&mut node);
                // Update end position
                if let AstNode::Object(obj) = &mut node {
                    obj.span.end = marker_to_pos(mark);
                    // A block mapping starts at its first key, which is where
                    // the event marker already points. A flow mapping starts at
                    // its "{", and a tagged one at its tag, both of which come
                    // first, so take whichever is earlier.
                    if let Some(first) = obj.entries.first() {
                        let key_start = first.key_span.start;
                        let start = obj.span.start;
                        if (key_start.line, key_start.column) < (start.line, start.column) {
                            obj.span.start = key_start;
                        }
                    }
                }
                // Check for CFN function (single-key mapping)
                let node = if let AstNode::Object(ref obj) = node {
                    if obj.entries.len() == 1 {
                        let entry = &obj.entries[0];
                        if CFN_FUNCTIONS.contains(&entry.key.as_str()) {
                            AstNode::Function(FunctionNode {
                                name: entry.key.clone(),
                                args: Box::new(entry.value.clone()),
                                span: Span {
                                    // the mapping's own start, which is its
                                    // first key in block form and its "{" in
                                    // flow form
                                    start: obj.span.start,
                                    end: marker_to_pos(mark),
                                },
                                form: FunctionForm::LongForm,
                                key_span: Some(entry.key_span),
                            })
                        } else {
                            node
                        }
                    } else {
                        node
                    }
                } else {
                    node
                };
                // Wrap in function if tagged
                let node = if let Some(name) = func_name {
                    AstNode::Function(FunctionNode {
                        name,
                        args: Box::new(node),
                        span: Span {
                            start: marker_to_pos(start_mark),
                            end: marker_to_pos(mark),
                        },
                        form: FunctionForm::Shorthand,
                        key_span: None,
                    })
                } else {
                    node
                };
                self.register_anchor(anchor_id, &node);
                self.insert_node(node);
            }
            Event::Scalar(value, style, anchor_id, tag, anchor_start, quote_end) => {
                let start = marker_to_pos(mark);
                let span = Span {
                    // a tagged scalar starts at its tag, as PyYAML marks it
                    start: marker_to_pos(tag_mark(
                        &tag,
                        tag.is_some(),
                        anchor_start.unwrap_or(mark),
                    )),
                    // A quoted scalar ends past its closing quote, which the
                    // decoded value cannot say: escapes shorten it and
                    // multi-byte characters lengthen it. The other styles
                    // keep the length of their text.
                    end: quote_end.map(marker_to_pos).unwrap_or(Position {
                        line: start.line,
                        column: start.column + value.chars().count() as u32,
                    }),
                };

                // Check for tag-based function
                if let Some(func_name) = tag.as_ref().and_then(resolve_tag) {
                    let func_span = Span {
                        start: marker_to_pos(tag_mark(&tag, true, mark)),
                        end: span.end,
                    };
                    let inner = AstNode::String(StringNode {
                        value: value.clone(),
                        span,
                    });
                    let node = AstNode::Function(FunctionNode {
                        name: func_name.to_string(),
                        args: Box::new(inner),
                        span: func_span,
                        form: FunctionForm::Shorthand,
                        key_span: None,
                    });
                    self.insert_node(node);
                    return;
                }

                // An explicit type tag overrides both the quoting and the
                // implicit resolution below
                if let Some(t) = tag.as_ref().filter(|t| t.handle == YAML_TYPE_HANDLE) {
                    if let Some(result) = coerce_type_tag(&t.suffix, &value, span) {
                        match result {
                            Ok(node) => {
                                self.register_anchor(anchor_id, &node);
                                self.insert_node(node);
                            }
                            Err(message) => self.scalar_error = Some((message, span.start)),
                        }
                        return;
                    }
                }

                // Quoted strings stay as strings
                let node = if style != TScalarStyle::Plain {
                    AstNode::String(StringNode { value, span })
                } else if let Some(b) = resolve_yaml11_bool(&value) {
                    AstNode::Bool(BoolNode { value: b, span })
                } else {
                    match value.as_str() {
                        "true" | "True" | "TRUE" => AstNode::Bool(BoolNode { value: true, span }),
                        "false" | "False" | "FALSE" => {
                            AstNode::Bool(BoolNode { value: false, span })
                        }
                        "~" | "null" | "Null" | "NULL" | "" => AstNode::Null(NullNode { span }),
                        _ => {
                            if let Some((n, int_repr)) = resolve_yaml11_number(&value) {
                                AstNode::Number(NumberNode {
                                    value: n,
                                    span,
                                    int_repr,
                                })
                            } else {
                                AstNode::String(StringNode { value, span })
                            }
                        }
                    }
                };
                self.register_anchor(anchor_id, &node);
                self.insert_node(node);
            }
            Event::Alias(id) => {
                // An alias resolves to the anchored node, which keeps the
                // anchor's span, matching PyYAML's shared object
                if let Some((node, count)) = self.anchors.get(&id) {
                    let (node, count) = (node.clone(), *count);
                    self.expanded_nodes += count;
                    if self.expanded_nodes > MAX_EXPANDED_NODES {
                        self.expansion_exceeded = true;
                        return;
                    }
                    self.alias_uses
                        .push((id, marker_to_pos(mark), self.current_path()));
                    self.insert_node(node);
                }
            }
        }
    }
}

/// Parse YAML text into an AstNode.
pub fn parse_yaml(input: &str) -> Result<AstNode, ParseError> {
    parse_yaml_with_aliases(input).map(|(node, _)| node)
}

/// The problem alone, without the parser's leading context clause.
///
/// The vendored parser writes "while parsing a block mapping, did not find
/// expected key" as one string, where PyYAML kept the context in a separate
/// attribute that cfn-lint never showed. Splitting here rather than editing
/// the ~33 message sites keeps the vendored scanner and parser untouched.
fn problem_of(info: &str) -> &str {
    info.strip_prefix("while ")
        .and_then(|rest| rest.split_once(", "))
        .map_or(info, |(_context, problem)| problem)
}

/// The first character PyYAML's reader refuses: anything outside TAB, LF, CR,
/// U+0020-U+007E, U+0085, U+00A0-U+D7FF and U+E000-U+FFFD (astral is fine).
/// Position is a character index, as PyYAML reports it. JSON is not checked
/// here: it allows U+007F-U+009F raw and takes a separate path.
fn check_yaml_characters(input: &str) -> Result<(), ParseError> {
    let ok = |c: char| {
        matches!(c, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{A0}'..='\u{D7FF}')
            || matches!(c, '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
    };
    match input.find(|c: char| !ok(c)) {
        None => Ok(()),
        Some(at) => Err(ParseError::InvalidCharacter {
            character: input[at..].chars().next().map_or(0, u32::from),
            position: input[..at].chars().count(),
        }),
    }
}

/// Parse YAML text, also reporting every alias used in the source.
pub fn parse_yaml_with_aliases(input: &str) -> Result<(AstNode, Vec<YamlAliasUse>), ParseError> {
    check_yaml_characters(input)?;
    let mut loader = CfnYamlLoader::new();
    let mut parser = Parser::new(input.chars());
    parser
        .load(&mut loader, true)
        .map_err(|e| ParseError::Yaml {
            problem: problem_of(e.info()).to_string(),
            line: u32::try_from(e.marker().line().saturating_sub(1)).unwrap_or(u32::MAX),
            column: u32::try_from(e.marker().col()).unwrap_or(u32::MAX),
        })?;
    if loader.expansion_exceeded {
        return Err(ParseError::AliasExpansionTooLarge(MAX_EXPANDED_NODES));
    }
    if let Some((problem, at)) = loader.scalar_error {
        return Err(ParseError::Yaml {
            problem,
            line: at.line,
            column: at.column,
        });
    }
    if let (Some(first), Some(second)) = (loader.first_root, loader.second_doc) {
        return Err(ParseError::MultipleDocuments { first, second });
    }
    let node = loader.result.ok_or(ParseError::EmptyDocument)?;
    let aliases = loader
        .alias_uses
        .into_iter()
        .map(|(id, start, path)| {
            let name = parser.anchor_name(id).unwrap_or_default().to_string();
            // the token is "*name", so the end is that many columns along
            let end = Position {
                line: start.line,
                column: start.column + 1 + name.chars().count() as u32,
            };
            YamlAliasUse {
                name,
                path,
                span: Span { start, end },
            }
        })
        .collect();
    Ok((node, aliases))
}

/// Parse YAML text leniently — on error, recover the partial AST built so far.
/// Returns (ast, errors) where errors is empty on success.
pub fn parse_yaml_lenient(input: &str) -> (Option<AstNode>, Vec<String>) {
    let mut loader = CfnYamlLoader::new();
    let mut parser = Parser::new(input.chars());
    let mut errors = Vec::new();

    if let Err(e) = parser.load(&mut loader, true) {
        let error_line = (e.marker().line() as u32).saturating_sub(1);
        let error_col = e.marker().col() as u32;
        errors.push(e.to_string());

        // Recover partial AST: unwind the doc_stack, closing each open node
        // and inserting it into its parent, bottom-up.
        while loader.doc_stack.len() > 1 {
            // Handle any pending key at this level (incomplete key without value).
            // `pending_key_stack` only tracks Object levels (MappingStart pushes it),
            // but `doc_stack` holds Objects AND Arrays. Only consume the pending key
            // when the top of `doc_stack` is the Object it belongs to — otherwise
            // `.take()` would steal an ancestor Object's key while the inner Object
            // guard blocks insertion, silently dropping the key-value pair.
            if matches!(
                loader.doc_stack.last().map(|(n, _)| n),
                Some(AstNode::Object(_))
            ) {
                if let Some(pending) = loader.pending_key_stack.last_mut() {
                    if let Some(pk) = pending.take() {
                        // Key was started but no value — insert with null value
                        if let Some((AstNode::Object(obj), _)) = loader.doc_stack.last_mut() {
                            obj.entries.push(ObjectEntry {
                                key_node: pk.key_node,
                                key: pk.key,
                                value: AstNode::Null(NullNode { span: pk.key_span }),
                                key_span: pk.key_span,
                            });
                        }
                    }
                }
            }

            let (mut node, func_name) = loader.doc_stack.pop().unwrap();

            // Pop the pending_key_stack for this mapping level
            if matches!(node, AstNode::Object(_)) {
                loader.pending_key_stack.pop();
            }

            // Update end span to cover up to the error position
            match &mut node {
                AstNode::Object(obj) => {
                    obj.span.end = Position {
                        line: error_line,
                        column: error_col,
                    };
                }
                AstNode::Array(arr) => {
                    arr.span.end = Position {
                        line: error_line,
                        column: error_col,
                    };
                }
                _ => {}
            }

            // Wrap in function if tagged
            let node = if let Some(name) = func_name {
                let span = node.span();
                AstNode::Function(FunctionNode {
                    name,
                    args: Box::new(node),
                    span,
                    form: FunctionForm::Shorthand,
                    key_span: None,
                })
            } else {
                node
            };

            // Insert into parent
            if let Some(parent) = loader.doc_stack.last_mut() {
                match &mut parent.0 {
                    AstNode::Array(arr) => arr.elements.push(node),
                    AstNode::Object(obj) => {
                        // Check if parent has a pending key waiting for this value
                        let pending = loader.pending_key_stack.last_mut().and_then(|p| p.take());
                        if let Some(pk) = pending {
                            obj.entries.push(ObjectEntry {
                                key_node: pk.key_node,
                                key: pk.key,
                                value: node,
                                key_span: pk.key_span,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }

        // The last item on the stack is the root
        if let Some((node, _)) = loader.doc_stack.pop() {
            loader.result = Some(node);
        }

        // Try to recover content after the error by finding the next valid
        // top-level or sibling key and parsing from there.
        if let Some(ref mut root) = loader.result {
            if let Some(root_obj) = root.as_object_mut() {
                let lines: Vec<&str> = input.lines().collect();
                let err_line = error_line as usize; // error_line is already 0-based (see above)

                // Find lines after the error that are at the root indentation level (col 0)
                // These are likely top-level keys like "Outputs:", "Parameters:", etc.
                for start_line in err_line..lines.len() {
                    let line = lines[start_line];
                    if !line.starts_with(' ')
                        && !line.starts_with('#')
                        && !line.trim().is_empty()
                        && line.contains(':')
                    {
                        // Found a potential top-level key — try parsing from here
                        let remaining = lines[start_line..].join("\n");
                        if let Ok(AstNode::Object(partial_obj)) = parse_yaml(&remaining) {
                            // Merge entries, adjusting line numbers
                            for mut entry in partial_obj.entries {
                                // Adjust spans
                                let offset = start_line as u32;
                                adjust_spans(&mut entry.value, offset);
                                entry.key_span.start.line += offset;
                                entry.key_span.end.line += offset;
                                if let AstNode::String(ref mut s) = entry.key_node {
                                    s.span.start.line += offset;
                                    s.span.end.line += offset;
                                }
                                root_obj.entries.push(entry);
                            }
                            root_obj.span.end = Position {
                                line: lines.len() as u32,
                                column: 0,
                            };
                        }
                        break;
                    }
                }

                // Also check for sibling keys at the same indent as the error
                // (e.g., another resource after a broken one)
                if err_line < lines.len() {
                    let err_indent = lines
                        .get(err_line)
                        .map(|l| l.len() - l.trim_start().len())
                        .unwrap_or(0);
                    for start_line in err_line..lines.len() {
                        let line = lines[start_line];
                        let indent = line.len() - line.trim_start().len();
                        if indent <= err_indent
                            && !line.trim().is_empty()
                            && line.contains(':')
                            && indent > 0
                        {
                            // Found a sibling key — try parsing a sub-document
                            let remaining = lines[start_line..].join("\n");
                            if let Ok(AstNode::Object(partial_obj)) = parse_yaml(&remaining) {
                                // Find the parent in the root to merge into
                                let offset = start_line as u32;
                                for mut entry in partial_obj.entries {
                                    adjust_spans(&mut entry.value, offset);
                                    entry.key_span.start.line += offset;
                                    entry.key_span.end.line += offset;
                                    if let AstNode::String(ref mut s) = entry.key_node {
                                        s.span.start.line += offset;
                                        s.span.end.line += offset;
                                    }
                                    // Try to find the right parent section
                                    merge_entry_into_parent(root_obj, entry, indent);
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    (loader.result, errors)
}

/// Adjust all spans in an AST node by adding a line offset.
fn adjust_spans(node: &mut AstNode, line_offset: u32) {
    match node {
        AstNode::Object(obj) => {
            obj.span.start.line += line_offset;
            obj.span.end.line += line_offset;
            for entry in &mut obj.entries {
                entry.key_span.start.line += line_offset;
                entry.key_span.end.line += line_offset;
                if let AstNode::String(ref mut s) = entry.key_node {
                    s.span.start.line += line_offset;
                    s.span.end.line += line_offset;
                }
                adjust_spans(&mut entry.value, line_offset);
            }
        }
        AstNode::Array(arr) => {
            arr.span.start.line += line_offset;
            arr.span.end.line += line_offset;
            for elem in &mut arr.elements {
                adjust_spans(elem, line_offset);
            }
        }
        AstNode::Function(func) => {
            func.span.start.line += line_offset;
            func.span.end.line += line_offset;
            adjust_spans(&mut func.args, line_offset);
        }
        AstNode::String(s) => {
            s.span.start.line += line_offset;
            s.span.end.line += line_offset;
        }
        AstNode::Number(n) => {
            n.span.start.line += line_offset;
            n.span.end.line += line_offset;
        }
        AstNode::Bool(b) => {
            b.span.start.line += line_offset;
            b.span.end.line += line_offset;
        }
        AstNode::Null(n) => {
            n.span.start.line += line_offset;
            n.span.end.line += line_offset;
        }
    }
}

/// Merge an entry into the appropriate parent object based on indentation.
fn merge_entry_into_parent(root: &mut ObjectNode, entry: ObjectEntry, indent: usize) {
    if indent == 0 {
        // Top-level entry
        root.entries.push(entry);
        return;
    }
    // Find the last entry at a lower indent level and merge into it
    for existing in root.entries.iter_mut().rev() {
        if let AstNode::Object(ref mut child_obj) = existing.value {
            child_obj.entries.push(entry);
            return;
        }
    }
    // Fallback: add to root
    root.entries.push(entry);
}

// ── JSON parsing via json-spanned-value ──

use json_spanned_value::spanned;

fn convert_json_spanned(value: &spanned::Value, idx: &LineIndex<'_>) -> AstNode {
    let span = idx.span(value.start()..value.end());

    match value.get_ref() {
        json_spanned_value::Value::Object(map) => {
            if map.len() == 1 {
                if let Some((key, val)) = map.iter().next() {
                    let key_str: &str = key.get_ref();
                    if CFN_FUNCTIONS.contains(&key_str) {
                        return AstNode::Function(FunctionNode {
                            name: key_str.to_string(),
                            args: Box::new(convert_json_spanned(val, idx)),
                            span,
                            form: FunctionForm::LongForm,
                            key_span: Some(
                                idx.span(
                                    key.start().saturating_add(1)..key.end().saturating_sub(1),
                                ),
                            ),
                        });
                    }
                }
            }
            let mut entries = Vec::new();
            for (key, val) in map.iter() {
                let key_str: &str = key.get_ref();
                let key_span = idx.span(key.start().saturating_add(1)..key.end().saturating_sub(1));
                entries.push(ObjectEntry {
                    key_node: AstNode::String(StringNode {
                        value: key_str.to_string(),
                        span: key_span,
                    }),
                    key: key_str.to_string(),
                    value: convert_json_spanned(val, idx),
                    key_span,
                });
            }
            AstNode::Object(ObjectNode {
                entries,
                span,
                using_merge: false,
            })
        }
        json_spanned_value::Value::Array(arr) => AstNode::Array(ArrayNode {
            elements: arr.iter().map(|v| convert_json_spanned(v, idx)).collect(),
            span,
        }),
        json_spanned_value::Value::String(s) => AstNode::String(StringNode {
            value: s.clone(),
            span,
        }),
        json_spanned_value::Value::Number(n) => {
            // JSON writes an integer without a dot or exponent, which is also
            // how serde_json distinguishes them
            let int_repr = n
                .as_i64()
                .map(|i| IntRepr {
                    digits: i.unsigned_abs().to_string(),
                    radix: 10,
                    negative: i < 0,
                })
                .or_else(|| {
                    n.as_u64().map(|u| IntRepr {
                        digits: u.to_string(),
                        radix: 10,
                        negative: false,
                    })
                })
                .or_else(|| {
                    // beyond u64 serde_json yields an f64, so read the digits
                    // the source actually wrote
                    let text = idx.text.get(value.start()..value.end())?.trim();
                    let (negative, body, _) = split_sign(text);
                    (!body.is_empty() && body.bytes().all(|b| b.is_ascii_digit())).then(|| {
                        IntRepr {
                            digits: body.to_string(),
                            radix: 10,
                            negative,
                        }
                    })
                });
            AstNode::Number(NumberNode {
                value: n.as_f64().unwrap_or(0.0),
                span,
                int_repr,
            })
        }
        json_spanned_value::Value::Bool(b) => AstNode::Bool(BoolNode { value: *b, span }),
        json_spanned_value::Value::Null => AstNode::Null(NullNode { span }),
    }
}

/// Parse JSON text into an AstNode.
pub fn parse_json(input: &str) -> Result<AstNode, ParseError> {
    let value: spanned::Value = json_spanned_value::from_str(input)?;
    let idx = LineIndex::new(input);
    Ok(convert_json_spanned(&value, &idx))
}

/// Parse JSON leniently — fix trailing commas, unclosed braces, empty lines.
pub fn parse_json_lenient(input: &str) -> (Option<AstNode>, Vec<String>) {
    if let Ok(node) = parse_json(input) {
        return (Some(node), vec![]);
    }

    let mut errors = Vec::new();
    let mut fixed = input.to_string();

    // Fix 1: Remove trailing commas before } or ]
    loop {
        let prev = fixed.clone();
        fixed = fixed
            .replace(", }", " }")
            .replace(",}", "}")
            .replace(", ]", " ]")
            .replace(",]", "]");
        // Also handle whitespace/newlines between comma and closing
        let re_obj = regex_trailing_comma(&fixed, '}');
        if let Some(f) = re_obj {
            fixed = f;
        }
        let re_arr = regex_trailing_comma(&fixed, ']');
        if let Some(f) = re_arr {
            fixed = f;
        }
        if fixed == prev {
            break;
        }
    }

    // Fix 2: Remove empty lines (lines with only whitespace)
    let lines: Vec<&str> = fixed.lines().collect();
    let fixed: String = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");

    if let Ok(node) = parse_json(&fixed) {
        errors.push("JSON repaired (trailing commas or empty lines removed)".to_string());
        return (Some(node), errors);
    }

    // Fix 3: Try closing unclosed braces/brackets
    let mut open_braces = 0i32;
    let mut open_brackets = 0i32;
    let mut in_string = false;
    let mut escape_next = false;
    for ch in fixed.chars() {
        if escape_next {
            escape_next = false;
            continue;
        }
        if in_string {
            if ch == '\\' {
                escape_next = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            continue;
        }
        match ch {
            '{' => open_braces += 1,
            '}' => open_braces -= 1,
            '[' => open_brackets += 1,
            ']' => open_brackets -= 1,
            _ => {}
        }
    }
    let mut closed = fixed.clone();
    for _ in 0..open_brackets {
        closed.push(']');
    }
    for _ in 0..open_braces {
        closed.push('}');
    }

    if let Ok(node) = parse_json(&closed) {
        errors.push("JSON repaired (unclosed braces/brackets)".to_string());
        return (Some(node), errors);
    }

    errors.push("JSON parse failed".to_string());
    (None, errors)
}

/// Remove trailing comma before a closing delimiter, handling whitespace/newlines.
fn regex_trailing_comma(input: &str, closing: char) -> Option<String> {
    let bytes = input.as_bytes();
    let mut result = Vec::from(bytes);
    let mut changed = false;
    let mut i = 0;
    while i < result.len() {
        if result[i] == b',' {
            // Look ahead past whitespace/newlines for closing delimiter
            let mut j = i + 1;
            while j < result.len()
                && (result[j] == b' '
                    || result[j] == b'\n'
                    || result[j] == b'\r'
                    || result[j] == b'\t')
            {
                j += 1;
            }
            if j < result.len() && result[j] == closing as u8 {
                result[i] = b' '; // Replace comma with space
                changed = true;
            }
        }
        i += 1;
    }
    if changed {
        Some(String::from_utf8(result).ok()?)
    } else {
        None
    }
}

/// Parse text as YAML or JSON (auto-detect by first non-whitespace char).
pub fn parse(input: &str) -> Result<AstNode, ParseError> {
    parse_with_aliases(input).map(|(node, _)| node)
}

/// Auto-detecting parse that also reports aliases. JSON has none.
pub fn parse_with_aliases(input: &str) -> Result<(AstNode, Vec<YamlAliasUse>), ParseError> {
    let trimmed = input.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_json(input).map(|node| (node, Vec::new()))
    } else {
        parse_yaml_with_aliases(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Context;
    use std::sync::Arc;

    fn obj(ast: &AstNode) -> &ObjectNode {
        match ast {
            AstNode::Object(o) => o,
            other => panic!("expected object, got {other:?}"),
        }
    }

    fn function_at<'a>(ast: &'a AstNode, key: &str) -> Option<&'a FunctionNode> {
        match ast {
            AstNode::Object(o) => match o.get(key) {
                Some(AstNode::Function(f)) => Some(f),
                _ => None,
            },
            _ => None,
        }
    }

    /// Any "!Foo" is "Fn::Foo", which is what PyYAML's multi-constructor does.
    #[test]
    fn test_shorthand_tags_take_the_fn_prefix() {
        for (src, want) in [
            ("k: !Contains [a, b]\n", "Fn::Contains"),
            ("k: !EachMemberIn [a, b]\n", "Fn::EachMemberIn"),
            ("k: !RefAll x\n", "Fn::RefAll"),
            ("k: !ValueOf [a, b]\n", "Fn::ValueOf"),
            ("k: !ValueOfAll [a, b]\n", "Fn::ValueOfAll"),
            ("k: !EachMemberEquals [a, b]\n", "Fn::EachMemberEquals"),
            ("k: !Sub x\n", "Fn::Sub"),
            // a function we have never heard of still keeps its name, which is
            // how a misspelling reaches the rule that reports it
            ("k: !Reff Foo\n", "Fn::Reff"),
            ("k: !TotallyMadeUp Foo\n", "Fn::TotallyMadeUp"),
        ] {
            let ast = parse_yaml(src).expect("parses");
            let f = function_at(&ast, "k").unwrap_or_else(|| panic!("{src} should be a function"));
            assert_eq!(f.name, want, "{src}");
        }
    }

    #[test]
    fn test_ref_and_condition_keep_their_bare_names() {
        for (src, want) in [("k: !Ref Foo\n", "Ref"), ("k: !Condition C\n", "Condition")] {
            let ast = parse_yaml(src).expect("parses");
            let f = function_at(&ast, "k").unwrap_or_else(|| panic!("{src} should be a function"));
            assert_eq!(f.name, want, "{src}");
        }
    }

    /// An explicit type tag overrides quoting and implicit resolution alike.
    #[test]
    fn test_type_tags_coerce_the_scalar() {
        let ast = parse_yaml("k: !!str 5\n").expect("parses");
        assert_eq!(obj(&ast).get("k").and_then(|n| n.as_str()), Some("5"));

        // a plain 1e3 is a string, but the float constructor is laxer
        for (src, want) in [
            ("k: !!float \"1e3\"\n", 1000.0),
            ("k: !!float 2\n", 2.0),
            ("k: !!float \".inf\"\n", f64::INFINITY),
        ] {
            let ast = parse_yaml(src).expect("parses");
            assert_eq!(
                obj(&ast).get("k").and_then(|n| n.as_f64()),
                Some(want),
                "{src}"
            );
        }

        // the int constructor keeps the radix prefixes
        for (src, want) in [
            ("k: !!int \"010\"\n", 8.0),
            ("k: !!int \"0x10\"\n", 16.0),
            ("k: !!int \"1_000\"\n", 1000.0),
        ] {
            let ast = parse_yaml(src).expect("parses");
            assert_eq!(
                obj(&ast).get("k").and_then(|n| n.as_f64()),
                Some(want),
                "{src}"
            );
        }

        // bool is looked up lowercased, so it takes more than the plain form
        for (src, want) in [
            ("k: !!bool \"TRUE\"\n", true),
            ("k: !!bool \"yes\"\n", true),
            ("k: !!bool \"off\"\n", false),
        ] {
            let ast = parse_yaml(src).expect("parses");
            assert_eq!(
                obj(&ast).get("k").and_then(|n| n.as_bool()),
                Some(want),
                "{src}"
            );
        }

        // a null tag discards whatever was written
        for src in ["k: !!null \"\"\n", "k: !!null\n", "k: !!null \"x\"\n"] {
            let ast = parse_yaml(src).expect("parses");
            assert!(
                matches!(obj(&ast).get("k"), Some(AstNode::Null(_))),
                "{src}"
            );
        }
    }

    /// PyYAML raises for these, so parsing must fail rather than guess.
    #[test]
    fn test_type_tags_reject_a_value_the_type_cannot_take() {
        for src in [
            "k: !!int \"abc\"\n",
            "k: !!int \"1.5\"\n",
            "k: !!float \"abc\"\n",
            "k: !!bool \"maybe\"\n",
        ] {
            assert!(parse_yaml(src).is_err(), "{src} should not parse");
        }
    }

    /// Neither a YAML type tag nor a non-specific tag introduces a function.
    #[test]
    fn test_non_function_tags_are_left_alone() {
        for src in ["k: !!str 5\n", "k: !!int \"5\"\n", "k: ! \"Ref\"\n"] {
            let ast = parse_yaml(src).expect("parses");
            assert!(
                function_at(&ast, "k").is_none(),
                "{src} should not become a function"
            );
        }
    }

    /// Each case is what PyYAML's YAML 1.1 resolver produces.
    #[test]
    fn test_yaml11_number_resolution() {
        let int_cases = [
            ("1", 1.0),
            ("0", 0.0),
            ("+7", 7.0),
            ("-3", -3.0),
            ("010", 8.0),
            ("0644", 420.0),
            ("0x10", 16.0),
            ("0b101", 5.0),
            ("1_000", 1000.0),
            ("1:30", 90.0),
            ("-1:30", -90.0),
        ];
        for (src, want) in int_cases {
            let (value, repr) = resolve_yaml11_number(src)
                .unwrap_or_else(|| panic!("{src} should resolve as a number"));
            assert!(repr.is_some(), "{src} should resolve as an integer");
            assert_eq!(value, want, "{src}");
        }

        let float_cases = [
            ("1.0", 1.0),
            ("1.", 1.0),
            (".5", 0.5),
            ("1.5e-3", 0.0015),
            ("1.0e+3", 1000.0),
            ("1_000.5", 1000.5),
            ("1:30.5", 90.5),
        ];
        for (src, want) in float_cases {
            let (value, repr) = resolve_yaml11_number(src)
                .unwrap_or_else(|| panic!("{src} should resolve as a number"));
            assert!(repr.is_none(), "{src} should resolve as a float");
            assert_eq!(value, want, "{src}");
        }

        assert_eq!(
            resolve_yaml11_number(".inf").map(|r| r.0),
            Some(f64::INFINITY)
        );
        assert_eq!(
            resolve_yaml11_number("-.inf").map(|r| r.0),
            Some(f64::NEG_INFINITY)
        );
        assert!(resolve_yaml11_number(".nan").is_some_and(|r| r.0.is_nan()));
    }

    /// PyYAML leaves these as strings, and so must we.
    #[test]
    fn test_scalars_that_are_not_numbers() {
        for src in [
            "1e3",   // the float branch needs a dot
            "1e+3",  // and a dot, even with a signed exponent
            "1.0e3", // the exponent sign is mandatory
            "08",    // not octal, not decimal
            "0o10",  // YAML 1.1 has no 0o prefix
            "0X1f",  // the hex prefix is lowercase only
            "-.5",   // the leading-dot branch takes no sign
            "+.5", "nan", "inf", "", "1.2.3", "1:60", "abc", "-", "0x",
        ] {
            assert!(
                resolve_yaml11_number(src).is_none(),
                "{src:?} should not resolve as a number"
            );
        }
    }

    #[test]
    fn test_integer_digits_survive_f64() {
        let (_, repr) = resolve_yaml11_number("123456789012345678901234567890").expect("number");
        let repr = repr.expect("an integer");
        assert_eq!(repr.digits, "123456789012345678901234567890");
        assert_eq!(repr.radix, 10);
        assert!(!repr.negative);
    }

    #[test]
    fn test_merge_key_splices_and_explicit_wins() {
        let src = "a: &x\n  k: base\n  only: 1\nb:\n  <<: *x\n  k: mine\n";
        let ast = parse_yaml(src).expect("parses");
        let b = obj(obj(&ast).get("b").expect("b"));
        assert!(b.using_merge);
        // merged entries come first, so the explicit key wins in the dict
        assert_eq!(b.keys().collect::<Vec<_>>(), vec!["k", "only", "k"]);
        assert_eq!(b.entries.last().expect("last").value.as_str(), Some("mine"));
        assert!(!b.entries.iter().any(|e| e.key == "<<"));
    }

    #[test]
    fn test_merge_key_is_not_set_without_one() {
        let ast = parse_yaml("a:\n  k: v\n").expect("parses");
        assert!(!obj(obj(&ast).get("a").expect("a")).using_merge);
    }

    #[test]
    fn test_merge_from_a_sequence_prefers_the_earlier_source() {
        let src = "a: &x\n  k: fromA\nb: &y\n  k: fromB\nc:\n  <<: [*x, *y]\n";
        let ast = parse_yaml(src).expect("parses");
        let c = obj(obj(&ast).get("c").expect("c"));
        // spliced in reverse, so the earlier source lands last and wins
        assert_eq!(
            c.entries.last().expect("last").value.as_str(),
            Some("fromA")
        );
    }

    #[test]
    fn test_merge_only_marks_the_mapping_that_used_it() {
        let src = "a: &x\n  k: v\nouter:\n  inner:\n    <<: *x\n";
        let ast = parse_yaml(src).expect("parses");
        let outer = obj(obj(&ast).get("outer").expect("outer"));
        assert!(!outer.using_merge, "the parent did not use a merge key");
        assert!(obj(outer.get("inner").expect("inner")).using_merge);
    }

    #[test]
    fn test_alias_resolves_to_the_anchored_value() {
        let (ast, aliases) = parse_yaml_with_aliases("a: &x\n  k: v\nb: *x\n").expect("parses");
        let obj = match &ast {
            AstNode::Object(o) => o,
            other => panic!("expected object, got {other:?}"),
        };
        let a = format!("{:?}", obj.get("a").expect("a"));
        let b = format!("{:?}", obj.get("b").expect("b"));
        assert_eq!(a, b, "the alias should resolve to the anchored node");
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0].name, "x");
        assert_eq!(aliases[0].path, vec![PathSeg::Key("b".to_string())]);
    }

    #[test]
    fn test_alias_in_a_sequence_records_its_index() {
        let (_, aliases) = parse_yaml_with_aliases("a: &x 1\nb: [p, *x]\n").expect("parses");
        assert_eq!(aliases.len(), 1);
        assert_eq!(
            aliases[0].path,
            vec![PathSeg::Key("b".to_string()), PathSeg::Index(1)]
        );
    }

    #[test]
    fn test_alias_span_covers_the_alias_token() {
        let (_, aliases) = parse_yaml_with_aliases("a: &xy 1\nb: *xy\n").expect("parses");
        let span = aliases[0].span;
        assert_eq!(span.start.line, 1);
        assert_eq!(span.start.column, 3);
        assert_eq!(span.end.column, 6, "*xy is three characters past the start");
    }

    #[test]
    fn test_no_aliases_means_no_alias_records() {
        let (_, aliases) = parse_yaml_with_aliases("a: 1\nb: 2\n").expect("parses");
        assert!(aliases.is_empty());
    }

    #[test]
    fn test_nested_aliases_over_the_budget_are_rejected() {
        let mut src = String::from("L0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..8 {
            let refs = (0..10)
                .map(|_| format!("*a{}", i - 1))
                .collect::<Vec<_>>()
                .join(", ");
            src.push_str(&format!("L{i}: &a{i} [{refs}]\n"));
        }
        match parse_yaml_with_aliases(&src) {
            Err(ParseError::AliasExpansionTooLarge(limit)) => {
                assert_eq!(limit, MAX_EXPANDED_NODES)
            }
            other => panic!("expected the expansion guard to fire, got {other:?}"),
        }
    }

    #[test]
    fn test_modest_alias_expansion_is_allowed() {
        let src = "L0: &a0 [x, x]\nL1: &a1 [*a0, *a0]\nL2: [*a1, *a1]\n";
        let (ast, aliases) = parse_yaml_with_aliases(src).expect("well under the budget");
        assert_eq!(aliases.len(), 4, "two alias uses in L1 and two in L2");
        match &ast {
            AstNode::Object(o) => assert!(o.get("L2").is_some()),
            other => panic!("expected object, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_yaml_template() {
        let template = "AWSTemplateFormatVersion: '2010-09-09'\nParameters:\n  Env:\n    Type: String\nResources:\n  MyBucket:\n    Type: AWS::S3::Bucket\nOutputs:\n  BucketArn:\n    Value: !GetAtt MyBucket.Arn";
        let node = parse(template).unwrap();
        let ctx = Context::from_ast(Arc::new(node));
        assert!(ctx.parameters.contains_key("Env"));
        assert!(ctx.resources.contains_key("MyBucket"));
        assert!(ctx.outputs.contains_key("BucketArn"));
    }

    #[test]
    fn test_parse_yaml_tags() {
        let template = "Value: !Ref MyParam";
        let node = parse_yaml(template).unwrap();
        let value = node.get("Value").unwrap();
        let func = value.as_function().unwrap();
        assert_eq!(func.name, "Ref");
        assert_eq!(func.args.as_str(), Some("MyParam"));
    }

    #[test]
    fn test_quoted_scalar_ends_past_its_closing_quote() {
        // the decoded value is shorter than the source for the escapes, and
        // longer in bytes for the multi-byte character
        let template = "a: \"x\\n\\\"y\"\nb: 'é'\n";
        let node = parse_yaml(template).unwrap();
        // a: "x\n\"y"   the value starts at column 3 and spans 8 characters
        let a = node.get("a").unwrap().span();
        assert_eq!((a.start.column, a.end.column), (3, 11));
        // b: 'é'
        let b = node.get("b").unwrap().span();
        assert_eq!((b.start.column, b.end.column), (3, 6));
    }

    #[test]
    fn test_flow_single_pair_mapping_ends_at_the_next_token() {
        let template = "a: [ x, k: v , z ]\n";
        let node = parse_yaml(template).unwrap();
        let seq = node.get("a").unwrap().as_array().unwrap();
        // "k: v" sits at columns 8 to 12; the single-pair mapping ends where
        // the comma starts, past the space after "v"
        let pair = seq.elements[1].span();
        assert_eq!((pair.start.column, pair.end.column), (8, 13));
    }

    #[test]
    fn test_tagged_scalar_span_covers_tag() {
        let template = "TopicName: !Ref Environment";
        let node = parse_yaml(template).unwrap();
        let value = node.get("TopicName").unwrap();
        let func = value.as_function().unwrap();
        assert_eq!(func.name, "Ref");
        let span = func.span;
        // "TopicName: !Ref Environment"
        //  0         1111111111222222222
        //  0123456789012345678901234567
        // All 0-based now
        assert_eq!(span.start.line, 0);
        // !Ref starts at col 11, but yaml-rust2 reports scalar at col 16 (1-based=16, 0-based=15)
        // tag "!Ref " is 5 chars, so func start = 15 - 5 = 10
        assert!(
            span.start.column <= 11,
            "span start col {} should be <= 11",
            span.start.column
        );
        assert!(
            span.end.column >= 25,
            "span end col {} should be >= 25",
            span.end.column
        );
    }

    #[test]
    fn test_parse_yaml11_booleans() {
        let template = "Value: yes";
        let node = parse_yaml(template).unwrap();
        let value = node.get("Value").unwrap();
        assert_eq!(value.as_bool(), Some(true));
    }

    // --- C2: multi-line scalar line folding ---------------------------------
    // A single line break between content lines folds to one space; a blank
    // line (two consecutive breaks) folds to a newline. This mirrors the
    // behaviour of block scalars and the YAML spec's flow line folding.

    #[test]
    fn test_multiline_double_quoted_scalar_folds_to_space() {
        let template = "Value: \"first\n  second\"";
        let node = parse_yaml(template).unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("first second"));
    }

    #[test]
    fn test_multiline_single_quoted_scalar_folds_to_space() {
        let template = "Value: 'first\n  second'";
        let node = parse_yaml(template).unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("first second"));
    }

    #[test]
    fn test_blank_line_in_quoted_scalar_folds_to_newline() {
        // "first" <break> <break> "second" -> one newline is kept.
        let template = "Value: \"first\n\n  second\"";
        let node = parse_yaml(template).unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("first\nsecond"));
    }

    #[test]
    fn test_multiline_plain_scalar_folds_to_space() {
        let template = "Value: first\n  second";
        let node = parse_yaml(template).unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("first second"));
    }

    #[test]
    fn test_escaped_line_break_in_double_quoted_scalar_is_removed() {
        // A backslash at end of line inside a double-quoted scalar is a line
        // continuation: the break (and the following indentation) is removed
        // entirely, with no folded space. This is the case that relies on the
        // `leading_break.is_empty()` branch and would regress if the folding
        // condition were naively inverted.
        let template = "Value: \"first\\\n  second\"";
        let node = parse_yaml(template).unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("firstsecond"));
    }

    // --- C4: multiple %TAG directives must all be retained ------------------

    #[test]
    fn test_multiple_tag_directives_all_retained() {
        // Two %TAG directives are declared; a tag using the FIRST handle must
        // still resolve. Before the fix, the directive accumulator was reset
        // every loop iteration so only the last (`!b!`) survived, making
        // `!a!foo` fail with "the handle wasn't declared".
        let template = concat!(
            "%TAG !a! tag:example.com,2000:a/\n",
            "%TAG !b! tag:example.com,2000:b/\n",
            "---\n",
            "Value: !a!foo bar\n",
        );
        let result = parse_yaml(template);
        assert!(
            result.is_ok(),
            "both %TAG handles should be retained; got error: {:?}",
            result.err()
        );
        let node = result.unwrap();
        assert_eq!(node.get("Value").unwrap().as_str(), Some("bar"));
    }

    #[test]
    fn test_second_tag_directive_also_resolves() {
        // Symmetric check that the second handle resolves too.
        let template = concat!(
            "%TAG !a! tag:example.com,2000:a/\n",
            "%TAG !b! tag:example.com,2000:b/\n",
            "---\n",
            "Value: !b!foo bar\n",
        );
        assert!(parse_yaml(template).is_ok());
    }

    #[test]
    fn test_parse_json_template() {
        let input = r#"{"AWSTemplateFormatVersion": "2010-09-09", "Resources": {"B": {"Type": "AWS::S3::Bucket"}}}"#;
        let node = parse_json(input).unwrap();
        let ctx = Context::from_ast(Arc::new(node));
        assert!(ctx.resources.contains_key("B"));
    }

    // ── Lenient-parse error recovery ────────────────────────────────────

    #[test]
    fn test_lenient_recovery_preserves_top_level_sibling() {
        // C2: `parse_yaml_lenient` recovery must scan for post-error content
        // starting at the (already 0-based) error line, not one line earlier.
        // A broken, space-indented region is followed by a clean top-level
        // `Outputs:` section — recovery must salvage `Resources` (drained) and
        // the trailing `Outputs` sibling without merging broken-region content.
        let template = concat!(
            "Resources:\n",
            "  Bucket:\n",
            "    Type: AWS::S3::Bucket\n",
            "    Properties:\n",
            "      Name: [a, b}\n", // unterminated flow sequence
            "Outputs:\n",
            "  Name:\n",
            "    Value: hello\n",
        );
        let (ast, errors) = parse_yaml_lenient(template);
        assert!(!errors.is_empty(), "template should have produced an error");
        let root = ast.expect("recovery should yield a partial AST");
        let obj = root.as_object().expect("root should be an object");
        assert!(
            obj.contains_key("Resources"),
            "drained Resources should survive"
        );
        let outputs = obj
            .get("Outputs")
            .and_then(|o| o.as_object())
            .expect("trailing Outputs sibling should be recovered");
        let value = outputs
            .get("Name")
            .and_then(|o| o.as_object())
            .and_then(|o| o.get("Value"))
            .and_then(|v| v.as_str());
        assert_eq!(
            value,
            Some("hello"),
            "recovered Outputs content must be correct"
        );
    }

    #[test]
    fn test_lenient_recovery_keeps_ancestor_key_above_open_sequence() {
        // C3: at error time the top of `doc_stack` is an open Array (a block
        // sequence still being built), while an ancestor Object holds a pending
        // key (`ListKey`) whose value is that sequence. The drain loop must not
        // consume the ancestor's pending key from the wrong stack level.
        // Before the fix, `ListKey` was silently dropped (`Outer` came back
        // empty); after the fix it survives with its recovered sequence.
        let template = concat!(
            "Outer:\n",
            "  ListKey:\n",
            "    - one\n",
            "    - two\n",
            "\t- badtab\n", // tab indentation aborts the scanner mid-sequence
        );
        let (ast, errors) = parse_yaml_lenient(template);
        assert!(!errors.is_empty(), "template should have produced an error");
        let root = ast.expect("recovery should yield a partial AST");
        let outer = root
            .as_object()
            .and_then(|o| o.get("Outer"))
            .and_then(|o| o.as_object())
            .expect("Outer object should be recovered");
        assert!(
            outer.contains_key("ListKey"),
            "ancestor key above the open sequence must survive recovery; got keys {:?}",
            outer.keys().collect::<Vec<_>>()
        );
        let list = outer.get("ListKey").expect("ListKey must be present");
        assert!(
            matches!(list, AstNode::Array(_)),
            "ListKey value should be the recovered sequence, got {list:?}"
        );
    }
}

#[test]
fn test_nested_object_spans() {
    let template = "Resources:\n  AppBucket:\n    Type: AWS::S3::Bucket\n    Properties:\n      BucketName: test\n      VersioningConfiguration:\n        Status: Enabled\n\n      Tags:\n        - Key: Env\n          Value: dev";
    let node = parse_yaml(template).unwrap();

    let props = node
        .get("Resources")
        .unwrap()
        .get("AppBucket")
        .unwrap()
        .get("Properties")
        .unwrap();
    let props_obj = props.as_object().unwrap();
    for (k, v) in props_obj.iter() {
        let s = v.span();
        eprintln!(
            "  Properties.{}: {}:{} -> {}:{}",
            k, s.start.line, s.start.column, s.end.line, s.end.column
        );
    }

    use crate::traverse::object_context_at_position;

    // Line 7 is the blank line between "Status: Enabled" and "Tags:"
    // At col 6 (Properties key indent) -> should get Properties
    let result = object_context_at_position(&node, 7, 6);
    eprintln!(
        "object_context(7,6) -> {:?}",
        result.as_ref().map(|(_, p)| p)
    );
    assert!(result.is_some(), "should find context on blank line");
    let (_, ctx_path) = result.unwrap();
    assert_eq!(
        ctx_path,
        vec!["Resources", "AppBucket", "Properties"],
        "col 6 on blank line should resolve to Properties, got: {:?}",
        ctx_path
    );

    // At col 8 (VC child indent) -> should get VersioningConfiguration
    let result2 = object_context_at_position(&node, 7, 8);
    eprintln!(
        "object_context(7,8) -> {:?}",
        result2.as_ref().map(|(_, p)| p)
    );
    assert!(result2.is_some(), "should find context at col 8");
    let (_, ctx_path2) = result2.unwrap();
    assert_eq!(
        ctx_path2,
        vec![
            "Resources",
            "AppBucket",
            "Properties",
            "VersioningConfiguration"
        ],
        "col 8 on blank line should resolve to VC, got: {:?}",
        ctx_path2
    );
}

#[test]
fn test_func_spans() {
    let yaml = "Value: !Ref Environment";
    let node = parse_yaml(yaml).unwrap();
    let val = node.get("Value").unwrap();
    if let crate::node::AstNode::Function(f) = val {
        eprintln!(
            "func name={} span={}:{}-{}:{}",
            f.name, f.span.start.line, f.span.start.column, f.span.end.line, f.span.end.column
        );
        let args_span = f.args.span();
        eprintln!(
            "args span={}:{}-{}:{}",
            args_span.start.line, args_span.start.column, args_span.end.line, args_span.end.column
        );
    }

    let yaml2 = "Value: !GetAtt MyBucket.Arn";
    let node2 = parse_yaml(yaml2).unwrap();
    let val2 = node2.get("Value").unwrap();
    if let crate::node::AstNode::Function(f) = val2 {
        eprintln!("getatt dot: name={} args={:?}", f.name, f.args);
    }

    // Inline array form
    let yaml3 = "Value: !GetAtt [MyBucket, Arn]";
    let node3 = parse_yaml(yaml3).unwrap();
    let val3 = node3.get("Value").unwrap();
    eprintln!("getatt inline array: {:?}", val3);

    // Block array form
    let yaml4 = "Value:\n  Fn::GetAtt:\n    - MyBucket\n    - Arn";
    let node4 = parse_yaml(yaml4).unwrap();
    let val4 = node4.get("Value").unwrap();
    eprintln!("getatt block: {:?}", val4);

    // Plain string
    let yaml5 = "Type: AWS::S3::Bucket";
    let node5 = parse_yaml(yaml5).unwrap();
    let val5 = node5.get("Type").unwrap();
    let s = val5.span();
    eprintln!(
        "string span={}:{}-{}:{}",
        s.start.line, s.start.column, s.end.line, s.end.column
    );
}

/// Split an optional sign, returning (negative, rest). Rest may be empty.
fn split_sign(value: &str) -> (bool, &str, bool) {
    match value.strip_prefix('-') {
        Some(rest) => (true, rest, true),
        None => match value.strip_prefix('+') {
            Some(rest) => (false, rest, true),
            None => (false, value, false),
        },
    }
}

/// Digits valid in `radix`, with YAML's `_` separators removed. None unless at
/// least one digit is present and every character is a digit or a separator.
fn digits_in(body: &str, radix: u32) -> Option<String> {
    let mut digits = String::with_capacity(body.len());
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        if !c.is_digit(radix) {
            return None;
        }
        digits.push(c);
    }
    (!digits.is_empty()).then_some(digits)
}

/// A YAML 1.1 sexagesimal value: `1:30` is 90.
fn sexagesimal(body: &str, first_may_be_zero: bool) -> Option<i128> {
    let mut parts = body.split(':');
    let first = parts.next()?;
    if !first_may_be_zero && first.starts_with('0') {
        return None;
    }
    let mut acc: i128 = digits_in(first, 10)?.parse().ok()?;
    let mut count = 0;
    for part in parts {
        // each later part is [0-5]?[0-9]
        if part.is_empty() || part.len() > 2 || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if part.len() == 2 && !('0'..='5').contains(&part.as_bytes()[0].into()) {
            return None;
        }
        acc = acc.checked_mul(60)?.checked_add(part.parse().ok()?)?;
        count += 1;
    }
    (count > 0).then_some(acc)
}

/// Resolve a plain scalar as a YAML 1.1 integer, as PyYAML's resolver does.
fn resolve_yaml11_int(value: &str) -> Option<IntRepr> {
    let (negative, body, _) = split_sign(value);
    if let Some(rest) = body.strip_prefix("0b") {
        return digits_in(rest, 2).map(|digits| IntRepr {
            digits,
            radix: 2,
            negative,
        });
    }
    // lowercase only: PyYAML does not match "0X1f"
    if let Some(rest) = body.strip_prefix("0x") {
        return digits_in(rest, 16).map(|digits| IntRepr {
            digits,
            radix: 16,
            negative,
        });
    }
    if body == "0" {
        return Some(IntRepr {
            digits: "0".to_string(),
            radix: 10,
            negative,
        });
    }
    if let Some(rest) = body.strip_prefix('0') {
        return digits_in(rest, 8).map(|digits| IntRepr {
            digits,
            radix: 8,
            negative,
        });
    }
    if body.contains(':') {
        return sexagesimal(body, false).map(|v| IntRepr {
            digits: v.to_string(),
            radix: 10,
            negative,
        });
    }
    if body.starts_with(|c: char| c.is_ascii_digit() && c != '0') {
        return digits_in(body, 10).map(|digits| IntRepr {
            digits,
            radix: 10,
            negative,
        });
    }
    None
}

/// A mantissa with a dot and an optional signed exponent. `leading_dot` allows
/// the sign-less `.5` form, whose regex branch takes no sign.
fn float_decimal(body: &str, leading_dot: bool) -> Option<f64> {
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => {
            let (m, e) = body.split_at(i);
            let e = &e[1..];
            // the exponent sign is mandatory, which is why "1.0e3" is a string
            let (_, digits, signed) = split_sign(e);
            if !signed || digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (m, Some(e))
        }
        None => (body, None),
    };
    let (int_part, frac_part) = mantissa.split_once('.')?;
    if frac_part.contains('.') {
        return None;
    }
    let int_digits = if int_part.is_empty() {
        if !leading_dot {
            return None;
        }
        // ".5": at least one digit must follow the dot
        digits_in(frac_part, 10)?;
        String::new()
    } else {
        if !int_part.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        digits_in(int_part, 10)?
    };
    let frac_digits: String = frac_part.chars().filter(|&c| c != '_').collect();
    if !frac_digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut cleaned = String::new();
    cleaned.push_str(if int_digits.is_empty() {
        "0"
    } else {
        &int_digits
    });
    cleaned.push('.');
    cleaned.push_str(if frac_digits.is_empty() {
        "0"
    } else {
        &frac_digits
    });
    if let Some(e) = exponent {
        cleaned.push('e');
        cleaned.push_str(e);
    }
    cleaned.parse().ok()
}

/// Resolve a plain scalar as a YAML 1.1 float, as PyYAML's resolver does.
fn resolve_yaml11_float(value: &str) -> Option<f64> {
    if matches!(value, ".nan" | ".NaN" | ".NAN") {
        return Some(f64::NAN);
    }
    let (negative, body, signed) = split_sign(value);
    if matches!(body, ".inf" | ".Inf" | ".INF") {
        return Some(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if body.contains(':') {
        let (sexa, frac) = body.split_once('.')?;
        let whole = sexagesimal(sexa, true)? as f64;
        let frac: f64 = if frac.is_empty() {
            0.0
        } else {
            format!("0.{}", digits_in(frac, 10)?).parse().ok()?
        };
        let magnitude = whole + frac;
        return Some(if negative { -magnitude } else { magnitude });
    }
    // the sign-less ".5" branch is unavailable once a sign was written
    let magnitude = float_decimal(body, !signed)?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Resolve a plain scalar as a number, preferring the integer reading.
/// None means the scalar is not a number, so it stays a string.
fn resolve_yaml11_number(value: &str) -> Option<(f64, Option<IntRepr>)> {
    if let Some(repr) = resolve_yaml11_int(value) {
        let magnitude = int_magnitude_as_f64(&repr.digits, repr.radix);
        let value = if repr.negative { -magnitude } else { magnitude };
        return Some((value, Some(repr)));
    }
    resolve_yaml11_float(value).map(|f| (f, None))
}

/// Best-effort f64 for an integer's digits. Lossy above 2^53, which is why
/// `int_repr` carries the digits: that is the exact value.
fn int_magnitude_as_f64(digits: &str, radix: u32) -> f64 {
    if radix == 10 {
        return digits.parse().unwrap_or(f64::INFINITY);
    }
    digits.chars().fold(0.0f64, |acc, c| {
        acc * radix as f64 + c.to_digit(radix).unwrap_or(0) as f64
    })
}

#[cfg(test)]
mod problem_tests {
    use super::problem_of;

    #[test]
    fn a_context_clause_is_dropped() {
        assert_eq!(
            problem_of("while parsing a block mapping, did not find expected key"),
            "did not find expected key"
        );
    }

    #[test]
    fn a_problem_containing_a_comma_survives() {
        assert_eq!(
            problem_of("while parsing a flow mapping, did not find expected ',' or '}'"),
            "did not find expected ',' or '}'"
        );
    }

    #[test]
    fn a_message_with_no_context_is_unchanged() {
        assert_eq!(
            problem_of("invalid trailing content after double-quoted scalar"),
            "invalid trailing content after double-quoted scalar"
        );
    }
}

#[cfg(test)]
mod character_tests {
    use super::{parse_yaml, ParseError};

    fn bad(input: &str) -> Option<(u32, usize)> {
        match parse_yaml(input) {
            Err(ParseError::InvalidCharacter {
                character,
                position,
            }) => Some((character, position)),
            _ => None,
        }
    }

    #[test]
    fn characters_pyyaml_rejects_are_rejected() {
        for c in [
            '\0', '\u{1}', '\u{7f}', '\u{80}', '\u{9f}', '\u{fffe}', '\u{ffff}',
        ] {
            assert_eq!(bad(&format!("a: 'é{c}'")), Some((u32::from(c), 5)), "{c:?}");
        }
    }

    #[test]
    fn characters_pyyaml_accepts_are_accepted() {
        for c in [
            '\t',
            '\u{85}',
            '\u{a0}',
            '\u{feff}',
            '\u{fffd}',
            '\u{1f600}',
        ] {
            assert_eq!(bad(&format!("a: 'x{c}'")), None, "{c:?}");
        }
    }
}

#[cfg(test)]
mod line_break_tests {
    use super::parse_yaml;

    fn value(input: &str, key: &str) -> String {
        let ast = parse_yaml(input).unwrap();
        ast.get(key).and_then(|n| n.as_str()).unwrap().to_string()
    }

    #[test]
    fn nel_folds_to_a_space_like_pyyaml() {
        assert_eq!(value("a: 'x\u{85}  y'\n", "a"), "x y");
        assert_eq!(value("a: x\u{85}  y\n", "a"), "x y");
    }

    #[test]
    fn line_and_paragraph_separators_are_kept_like_pyyaml() {
        for c in ['\u{2028}', '\u{2029}'] {
            assert_eq!(value(&format!("a: \"x{c}  y\"\n"), "a"), format!("x{c}y"));
            assert_eq!(value(&format!("a: x{c}  y\n"), "a"), format!("x{c}y"));
        }
    }

    #[test]
    fn a_separator_counts_as_a_line_for_marks() {
        for c in ['\u{85}', '\u{2028}', '\u{2029}'] {
            let ast = parse_yaml(&format!("a: 1{c}b: 2\n")).unwrap();
            let entry = &ast.as_object().unwrap().entries[1];
            assert_eq!(entry.key_span.start.line, 1, "{c:?}");
        }
    }
}
