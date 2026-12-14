//! Property edits and application of text edits.

use serde_json::{Map, Value};

use super::format::{Edit, FormattingOptions, Range, format, is_eol};
use super::tree::{NodeId, NodeType, Segment, find_node_at_location, parse_tree};

/// Custom insertion-index callback of [`ModifyOptions`].
pub type InsertionIndexFn<'a> = dyn Fn(&[String]) -> usize;

/// Options of [`modify`] (`ModificationOptions`).
#[derive(Default)]
pub struct ModifyOptions<'a> {
    /// `None` returns the raw edit without formatting.
    pub formatting_options: Option<FormattingOptions>,
    pub is_array_insertion: bool,
    pub get_insertion_index: Option<&'a InsertionIndexFn<'a>>,
}

impl ModifyOptions<'_> {
    /// `{ formattingOptions: { tabSize: 2, insertSpaces: true } }`.
    pub fn formatted() -> Self {
        ModifyOptions {
            formatting_options: Some(FormattingOptions::default()),
            ..Default::default()
        }
    }
}

/// `applyEdit(text, edit)` (single edit).
pub fn apply_edit(text: &str, edit: &Edit) -> String {
    let mut out = String::with_capacity(text.len() + edit.content.len());
    out.push_str(&text[..edit.offset]);
    out.push_str(&edit.content);
    out.push_str(&text[edit.offset + edit.length..]);
    out
}

/// `applyEdits(text, edits)`; errors with `"Overlapping edit"`.
pub fn apply_edits(text: &str, edits: &[Edit]) -> Result<String, String> {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by(|a, b| a.offset.cmp(&b.offset).then(a.length.cmp(&b.length)));
    let mut text = text.to_string();
    let mut last_modified_offset = text.len();
    for e in sorted.iter().rev() {
        if e.offset + e.length <= last_modified_offset {
            text = apply_edit(&text, e);
        } else {
            return Err("Overlapping edit".into());
        }
        last_modified_offset = e.offset;
    }
    Ok(text)
}

fn stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

/// `modify(text, path, value, options)` (`setProperty`). `value: None`
/// removes the property / array item.
pub fn modify(
    text: &str,
    path: &[Segment],
    value: Option<&Value>,
    options: &ModifyOptions,
) -> Result<Vec<Edit>, String> {
    let mut path: Vec<Segment> = path.to_vec();
    let tree = parse_tree(text);
    let mut value: Option<Value> = value.cloned();
    let mut parent: Option<NodeId> = None;
    let mut last_segment: Option<Segment> = None;
    while let Some(segment) = path.pop() {
        parent = tree
            .as_ref()
            .and_then(|t| find_node_at_location(t, t.root, &path));
        let missing = parent.is_none() && value.is_some();
        last_segment = Some(segment.clone());
        if missing {
            let inner = value.take().unwrap();
            value = Some(match segment {
                Segment::Key(key) => {
                    let mut map = Map::new();
                    map.insert(key, inner);
                    Value::Object(map)
                }
                Segment::Index(_) => Value::Array(vec![inner]),
            });
        } else {
            break;
        }
    }

    let Some(parent) = parent else {
        // empty document
        let Some(value) = value else {
            return Err("Can not delete in empty document".into());
        };
        let (offset, length) = match &tree {
            Some(t) => (t.node(t.root).offset, t.node(t.root).length),
            None => (0, 0),
        };
        return Ok(with_formatting(
            text,
            Edit {
                offset,
                length,
                content: stringify(&value),
            },
            options,
        ));
    };
    let tree = tree.expect("parent implies tree");
    let p = tree.node(parent).clone();
    match (&p.kind, &last_segment) {
        (NodeType::Object, Some(Segment::Key(key))) => {
            let existing = find_node_at_location(&tree, parent, &[Segment::Key(key.clone())]);
            if let Some(existing) = existing {
                match value {
                    None => {
                        let Some(prop) = tree.node(existing).parent else {
                            return Err("Malformed AST".into());
                        };
                        let property_index =
                            p.children.iter().position(|c| *c == prop).unwrap_or(0);
                        let prop_node = tree.node(prop);
                        let mut remove_end = prop_node.offset + prop_node.length;
                        let remove_begin;
                        if property_index > 0 {
                            let previous = tree.node(p.children[property_index - 1]);
                            remove_begin = previous.offset + previous.length;
                        } else {
                            remove_begin = p.offset + 1;
                            if p.children.len() > 1 {
                                remove_end = tree.node(p.children[1]).offset;
                            }
                        }
                        Ok(with_formatting(
                            text,
                            Edit {
                                offset: remove_begin,
                                length: remove_end - remove_begin,
                                content: String::new(),
                            },
                            options,
                        ))
                    }
                    Some(value) => {
                        let e = tree.node(existing);
                        Ok(with_formatting(
                            text,
                            Edit {
                                offset: e.offset,
                                length: e.length,
                                content: stringify(&value),
                            },
                            options,
                        ))
                    }
                }
            } else {
                let Some(value) = value else {
                    return Ok(vec![]);
                };
                let new_property = format!(
                    "{}: {}",
                    stringify(&Value::String(key.clone())),
                    stringify(&value)
                );
                let index = match options.get_insertion_index {
                    Some(f) => {
                        let keys: Vec<String> = p
                            .children
                            .iter()
                            .map(|c| {
                                tree.node(*c)
                                    .children
                                    .first()
                                    .and_then(|k| tree.node(*k).value.as_ref())
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string()
                            })
                            .collect();
                        f(&keys)
                    }
                    None => p.children.len(),
                };
                let edit = if index > 0 {
                    let previous =
                        tree.node(p.children[(index - 1).min(p.children.len().saturating_sub(1))]);
                    Edit {
                        offset: previous.offset + previous.length,
                        length: 0,
                        content: format!(",{new_property}"),
                    }
                } else if p.children.is_empty() {
                    Edit {
                        offset: p.offset + 1,
                        length: 0,
                        content: new_property,
                    }
                } else {
                    Edit {
                        offset: p.offset + 1,
                        length: 0,
                        content: format!("{new_property},"),
                    }
                };
                Ok(with_formatting(text, edit, options))
            }
        }
        (NodeType::Array, Some(Segment::Index(index))) => {
            let insert_index = *index;
            let children = &p.children;
            if insert_index == -1 {
                // `${JSON.stringify(undefined)}` is the text "undefined" upstream.
                let new_property = value
                    .as_ref()
                    .map(stringify)
                    .unwrap_or_else(|| "undefined".into());
                let edit = if children.is_empty() {
                    Edit {
                        offset: p.offset + 1,
                        length: 0,
                        content: new_property,
                    }
                } else {
                    let previous = tree.node(*children.last().unwrap());
                    Edit {
                        offset: previous.offset + previous.length,
                        length: 0,
                        content: format!(",{new_property}"),
                    }
                };
                Ok(with_formatting(text, edit, options))
            } else if value.is_none() {
                let removal_index = insert_index;
                let out_of_range = || {
                    format!("Can not remove Array index {insert_index} as length is not sufficient")
                };
                if removal_index < 0 || removal_index as usize >= children.len() {
                    // upstream dereferences an undefined node (TypeError)
                    return Err(out_of_range());
                }
                let removal_index = removal_index as usize;
                let to_remove = tree.node(children[removal_index]);
                let edit = if children.len() == 1 {
                    Edit {
                        offset: p.offset + 1,
                        length: p.length - 2,
                        content: String::new(),
                    }
                } else if children.len() - 1 == removal_index {
                    let previous = tree.node(children[removal_index - 1]);
                    let offset = previous.offset + previous.length;
                    let parent_end_offset = p.offset + p.length;
                    Edit {
                        offset,
                        length: parent_end_offset - 2 - offset,
                        content: String::new(),
                    }
                } else {
                    Edit {
                        offset: to_remove.offset,
                        length: tree.node(children[removal_index + 1]).offset - to_remove.offset,
                        content: String::new(),
                    }
                };
                Ok(with_formatting(text, edit, options))
            } else {
                let value = value.unwrap();
                let new_property = stringify(&value);
                let last = insert_index.max(0) as usize;
                let edit =
                    if !options.is_array_insertion && children.len() > last && insert_index >= 0 {
                        let to_modify = tree.node(children[last]);
                        Edit {
                            offset: to_modify.offset,
                            length: to_modify.length,
                            content: new_property,
                        }
                    } else if children.is_empty() || insert_index == 0 {
                        Edit {
                            offset: p.offset + 1,
                            length: 0,
                            content: if children.is_empty() {
                                new_property
                            } else {
                                format!("{new_property},")
                            },
                        }
                    } else {
                        let index = if last > children.len() {
                            children.len()
                        } else {
                            last
                        };
                        let previous = tree.node(children[index - 1]);
                        Edit {
                            offset: previous.offset + previous.length,
                            length: 0,
                            content: format!(",{new_property}"),
                        }
                    };
                Ok(with_formatting(text, edit, options))
            }
        }
        _ => {
            let what = if matches!(last_segment, Some(Segment::Index(_))) {
                "property"
            } else {
                "index"
            };
            Err(format!(
                "Can not add {what} to parent of type {}",
                p.kind.as_str()
            ))
        }
    }
}

/// `removeProperty(text, path, options)`.
pub fn remove_property(
    text: &str,
    path: &[Segment],
    options: &ModifyOptions,
) -> Result<Vec<Edit>, String> {
    modify(text, path, None, options)
}

fn with_formatting(text: &str, edit: Edit, options: &ModifyOptions) -> Vec<Edit> {
    let Some(formatting) = &options.formatting_options else {
        return vec![edit];
    };
    let mut new_text = apply_edit(text, &edit);
    let mut begin = edit.offset as isize;
    let mut end = (edit.offset + edit.content.len()) as isize;
    if edit.length == 0 || edit.content.is_empty() {
        while begin > 0 && !is_eol(&new_text, (begin - 1) as usize) {
            begin -= 1;
        }
        while (end as usize) < new_text.len() && !is_eol(&new_text, end as usize) {
            end += 1;
        }
    }
    let formatting = FormattingOptions {
        keep_lines: false,
        ..formatting.clone()
    };
    let edits = format(
        &new_text,
        Some(Range {
            offset: begin as usize,
            length: (end - begin) as usize,
        }),
        &formatting,
    );
    for e in edits.iter().rev() {
        new_text = apply_edit(&new_text, e);
        begin = begin.min(e.offset as isize);
        end = end.max((e.offset + e.length) as isize);
        end += e.content.len() as isize - e.length as isize;
    }
    let edit_length = text.len() as isize - (new_text.len() as isize - end) - begin;
    vec![Edit {
        offset: begin as usize,
        length: edit_length as usize,
        content: new_text[begin as usize..end as usize].to_string(),
    }]
}

/// Convenience: `applyEdits(text, modify(text, path, value, options))`.
pub fn apply_modify(
    text: &str,
    path: &[Segment],
    value: Option<&Value>,
    options: &ModifyOptions,
) -> Result<String, String> {
    let edits = modify(text, path, value, options)?;
    apply_edits(text, &edits)
}
