//! Arena-backed parse trees and path navigation.

use serde_json::{Map, Value};

use super::parser::{ParseError, ParseErrorCode, ParseOptions, Visitor, visit};

/// Node kind of a parse tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    Object,
    Array,
    Property,
    String,
    Number,
    Boolean,
    Null,
}

impl NodeType {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeType::Object => "object",
            NodeType::Array => "array",
            NodeType::Property => "property",
            NodeType::String => "string",
            NodeType::Number => "number",
            NodeType::Boolean => "boolean",
            NodeType::Null => "null",
        }
    }
}

pub type NodeId = usize;

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub kind: NodeType,
    pub offset: usize,
    pub length: usize,
    pub colon_offset: Option<usize>,
    /// Leaf value (strings, numbers, booleans, null and property keys).
    pub value: Option<Value>,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

/// Arena-backed parse tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub root: NodeId,
}

impl Tree {
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }
}

fn node_type(value: &Value) -> NodeType {
    match value {
        Value::Bool(_) => NodeType::Boolean,
        Value::Number(_) => NodeType::Number,
        Value::String(_) => NodeType::String,
        Value::Array(_) => NodeType::Array,
        Value::Object(_) => NodeType::Object,
        Value::Null => NodeType::Null,
    }
}

struct TreeBuilder {
    nodes: Vec<Node>,
    root_children: Vec<NodeId>,
    /// `None` is the artificial root.
    current: Option<NodeId>,
    errors: Vec<ParseError>,
}

impl TreeBuilder {
    fn ensure_property_complete(&mut self, end_offset: usize) {
        if let Some(id) = self.current
            && self.nodes[id].kind == NodeType::Property
        {
            self.nodes[id].length = end_offset - self.nodes[id].offset;
            self.current = self.nodes[id].parent;
        }
    }
    fn on_value(&mut self, node: Node) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(node);
        match self.current {
            Some(parent) => self.nodes[parent].children.push(id),
            None => self.root_children.push(id),
        }
        id
    }
    fn container(&mut self, kind: NodeType, offset: usize) {
        let node = Node {
            kind,
            offset,
            length: 0,
            colon_offset: None,
            value: None,
            parent: self.current,
            children: vec![],
        };
        self.current = Some(self.on_value(node));
    }
    fn close(&mut self, offset: usize, length: usize) {
        if let Some(id) = self.current {
            self.nodes[id].length = offset + length - self.nodes[id].offset;
            self.current = self.nodes[id].parent;
        }
    }
}

impl Visitor for TreeBuilder {
    fn on_object_begin(&mut self, offset: usize, _: usize) {
        self.container(NodeType::Object, offset);
    }
    fn on_object_property(&mut self, name: &str, offset: usize, length: usize) {
        self.container(NodeType::Property, offset);
        let prop = self.current.expect("container() just set current");
        let id = self.nodes.len();
        self.nodes.push(Node {
            kind: NodeType::String,
            offset,
            length,
            colon_offset: None,
            value: Some(Value::String(name.to_string())),
            parent: Some(prop),
            children: vec![],
        });
        self.nodes[prop].children.push(id);
    }
    fn on_object_end(&mut self, offset: usize, length: usize) {
        self.ensure_property_complete(offset + length);
        self.close(offset, length);
        self.ensure_property_complete(offset + length);
    }
    fn on_array_begin(&mut self, offset: usize, _: usize) {
        self.container(NodeType::Array, offset);
    }
    fn on_array_end(&mut self, offset: usize, length: usize) {
        self.close(offset, length);
        self.ensure_property_complete(offset + length);
    }
    fn on_literal_value(&mut self, value: Value, offset: usize, length: usize) {
        let node = Node {
            kind: node_type(&value),
            offset,
            length,
            colon_offset: None,
            value: Some(value),
            parent: self.current,
            children: vec![],
        };
        self.on_value(node);
        self.ensure_property_complete(offset + length);
    }
    fn on_separator(&mut self, sep: char, offset: usize, _: usize) {
        if let Some(id) = self.current
            && self.nodes[id].kind == NodeType::Property
        {
            if sep == ':' {
                self.nodes[id].colon_offset = Some(offset);
            } else if sep == ',' {
                self.ensure_property_complete(offset);
            }
        }
    }
    fn on_error(&mut self, error: ParseErrorCode, offset: usize, length: usize) {
        self.errors.push(ParseError {
            error,
            offset,
            length,
        });
    }
}

/// `parseTree(text, errors, options)`.
pub fn parse_tree_with(text: &str, options: ParseOptions) -> (Option<Tree>, Vec<ParseError>) {
    let mut builder = TreeBuilder {
        nodes: Vec::new(),
        root_children: Vec::new(),
        current: None,
        errors: Vec::new(),
    };
    visit(text, &mut builder, options);
    let root = builder.root_children.first().copied();
    let tree = root.map(|root| {
        builder.nodes[root].parent = None;
        Tree {
            nodes: builder.nodes,
            root,
        }
    });
    (tree, builder.errors)
}

/// `parseTree(text)` with default options (as `setProperty` uses it).
pub fn parse_tree(text: &str) -> Option<Tree> {
    parse_tree_with(text, ParseOptions::default()).0
}

/// A path segment: property name or array index (`-1` means "append" for
/// [`modify`], like upstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    Index(isize),
}

impl From<&str> for Segment {
    fn from(value: &str) -> Self {
        Segment::Key(value.to_string())
    }
}
impl From<String> for Segment {
    fn from(value: String) -> Self {
        Segment::Key(value)
    }
}
impl From<isize> for Segment {
    fn from(value: isize) -> Self {
        Segment::Index(value)
    }
}

/// `findNodeAtLocation(root, path)` starting at `node`.
pub fn find_node_at_location(tree: &Tree, node: NodeId, path: &[Segment]) -> Option<NodeId> {
    let mut node = node;
    for segment in path {
        let current = tree.node(node);
        match segment {
            Segment::Key(key) => {
                if current.kind != NodeType::Object {
                    return None;
                }
                let mut found = false;
                for &property in &current.children {
                    let p = tree.node(property);
                    let key_matches = p
                        .children
                        .first()
                        .and_then(|k| tree.node(*k).value.as_ref())
                        .is_some_and(|v| v.as_str() == Some(key.as_str()));
                    if key_matches && p.children.len() == 2 {
                        node = p.children[1];
                        found = true;
                        break;
                    }
                }
                if !found {
                    return None;
                }
            }
            Segment::Index(index) => {
                if current.kind != NodeType::Array
                    || *index < 0
                    || *index as usize >= current.children.len()
                {
                    return None;
                }
                node = current.children[*index as usize];
            }
        }
    }
    Some(node)
}

/// `getNodePath(node)`.
pub fn get_node_path(tree: &Tree, node: NodeId) -> Vec<Segment> {
    let Some(parent) = tree.node(node).parent else {
        return vec![];
    };
    let mut path = get_node_path(tree, parent);
    let p = tree.node(parent);
    if p.kind == NodeType::Property {
        if let Some(Value::String(key)) =
            p.children.first().and_then(|k| tree.node(*k).value.clone())
        {
            path.push(Segment::Key(key));
        }
    } else if p.kind == NodeType::Array
        && let Some(index) = p.children.iter().position(|c| *c == node)
    {
        path.push(Segment::Index(index as isize));
    }
    path
}

/// `getNodeValue(node)`; `None` for property nodes (upstream `undefined`).
pub fn get_node_value(tree: &Tree, node: NodeId) -> Option<Value> {
    let n = tree.node(node);
    match n.kind {
        NodeType::Array => Some(Value::Array(
            n.children
                .iter()
                .map(|c| get_node_value(tree, *c).unwrap_or(Value::Null))
                .collect(),
        )),
        NodeType::Object => {
            let mut map = Map::new();
            for &prop in &n.children {
                let p = tree.node(prop);
                if let (Some(key), Some(value)) = (p.children.first(), p.children.get(1)) {
                    let key = match &tree.node(*key).value {
                        Some(Value::String(s)) => s.clone(),
                        _ => continue,
                    };
                    if let Some(v) = get_node_value(tree, *value) {
                        map.insert(key, v);
                    }
                }
            }
            Some(Value::Object(map))
        }
        NodeType::Null | NodeType::String | NodeType::Number | NodeType::Boolean => n.value.clone(),
        NodeType::Property => None,
    }
}

// ---------------------------------------------------------------------------
// Format
