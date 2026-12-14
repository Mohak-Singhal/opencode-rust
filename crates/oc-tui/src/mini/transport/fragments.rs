//! Streaming text fragments (`stream-v2.fragment.ts`): projection, deltas, completion, and restore.

use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
struct Fragment {
    text: String,
    projected: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FragmentUpdate {
    pub key: String,
    pub part_id: String,
    pub previous: String,
    pub text: String,
}

pub enum Restore {
    Append(String),
    Covered,
    Conflict,
}

/// `createFragmentReconciler()`.
#[derive(Clone, Debug, Default)]
pub struct Fragments {
    map: HashMap<String, Fragment>,
}

pub fn fragment_ref(message_id: &str, kind: &str, ordinal: i64) -> (String, String) {
    (message_id.to_string(), format!("{kind}:{ordinal}"))
}

pub(super) fn key(message_id: &str, part_id: &str) -> String {
    format!("{message_id}\u{0}{part_id}")
}

impl Fragments {
    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn value(&self, message_id: &str, part_id: &str) -> Option<&str> {
        self.map
            .get(&key(message_id, part_id))
            .map(|f| f.text.as_str())
    }

    pub fn project(
        &mut self,
        message_id: &str,
        part_id: &str,
        text: &str,
        visible: bool,
    ) -> FragmentUpdate {
        let id = key(message_id, part_id);
        let current = self.map.get(&id).cloned();
        self.map.insert(
            id.clone(),
            Fragment {
                text: text.into(),
                projected: if visible {
                    Some(text.into())
                } else {
                    current.as_ref().and_then(|c| c.projected.clone())
                },
            },
        );
        FragmentUpdate {
            key: id,
            part_id: part_id.into(),
            previous: current.map(|c| c.text).unwrap_or_default(),
            text: text.into(),
        }
    }

    pub fn delta(
        &mut self,
        message_id: &str,
        part_id: &str,
        delta: &str,
    ) -> Option<FragmentUpdate> {
        let id = key(message_id, part_id);
        if let Some(cur) = self.map.get_mut(&id)
            && let Some(projected) = cur.projected.as_mut()
            && !projected.is_empty()
            && let Some(i) = projected.find(delta)
        {
            *projected = projected[i + delta.len()..].to_string();
            return None;
        }
        let current = self.map.get(&id).cloned();
        let previous = current.as_ref().map(|c| c.text.clone()).unwrap_or_default();
        let text = format!("{previous}{delta}");
        self.map.insert(
            id.clone(),
            Fragment {
                text: text.clone(),
                projected: current.and_then(|c| c.projected),
            },
        );
        Some(FragmentUpdate {
            key: id,
            part_id: part_id.into(),
            previous,
            text,
        })
    }

    pub fn end(&mut self, message_id: &str, part_id: &str, text: &str) -> FragmentUpdate {
        let id = key(message_id, part_id);
        let previous = self
            .map
            .get(&id)
            .map(|c| c.text.clone())
            .unwrap_or_default();
        self.map.insert(
            id.clone(),
            Fragment {
                text: text.into(),
                projected: None,
            },
        );
        FragmentUpdate {
            key: id,
            part_id: part_id.into(),
            previous,
            text: text.into(),
        }
    }

    pub fn restore(&mut self, message_id: &str, part_id: &str, text: &str) -> Restore {
        let id = key(message_id, part_id);
        match self.map.get(&id).cloned() {
            None => {
                self.map.insert(
                    id,
                    Fragment {
                        text: text.into(),
                        projected: Some(text.into()),
                    },
                );
                Restore::Append(text.into())
            }
            Some(cur) if text.starts_with(&cur.text) => {
                let suffix = text[cur.text.len()..].to_string();
                self.map.insert(
                    id,
                    Fragment {
                        text: text.into(),
                        projected: Some(text.into()),
                    },
                );
                Restore::Append(suffix)
            }
            Some(cur) if cur.text.starts_with(text) => Restore::Covered,
            _ => Restore::Conflict,
        }
    }
}
