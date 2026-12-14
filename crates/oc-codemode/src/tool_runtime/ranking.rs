//! Search ranking: field-weighted BM25 with a brevity boost, word splitting and stemming, prefix matches, and exact
//! path lookup.

use std::collections::HashMap;

use super::{ExactLookup, Prepared, SearchEntry, compare_text, tool_expression};

// Standard field-weighted BM25 (k1 1.2, b 0.75) plus a preference for short names: name, namespace, description,
// namespace description, parameter names.
const FIELD_WEIGHTS: [f64; 5] = [3.0, 2.0, 1.0, 0.4, 0.3];
const K1: f64 = 1.2;
const LENGTH_NORMALIZATION: f64 = 0.75;
/// score × (1 + BREVITY_BOOST / words in the tool name): "users" prefers `list_users` over `list_user_groups`.
const BREVITY_BOOST: f64 = 0.5;
/// A query word of 4+ letters also matches longer words it starts with, at this weight: `term` → `terminal`.
const PREFIX_WEIGHT: f64 = 0.3;

fn lower_or_digit(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

/// Words split at case changes and non-alphanumerics: `listUserGroups` → list, user, groups.
pub(super) fn split_words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if i + 1 < chars.len() && lower_or_digit(c) && chars[i + 1].is_ascii_uppercase() {
            spaced.push(c);
            spaced.push(' ');
            spaced.push(chars[i + 1]);
            i += 2;
        } else {
            spaced.push(c);
            i += 1;
        }
    }
    spaced
        .to_lowercase()
        .split(|c: char| !lower_or_digit(c))
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// Plural endings only, applied the same everywhere: `settings` → `setting`, `statuses` → `status`, `vms` → `vm`.
fn stem(word: String) -> String {
    let len = word.len();
    if len > 4 && word.ends_with("ies") {
        return format!("{}y", &word[..len - 3]);
    }
    if len > 4
        && ["sses", "shes", "ches", "xes", "zes", "uses"]
            .iter()
            .any(|e| word.ends_with(e))
    {
        return word[..len - 2].to_string();
    }
    if len > 2 && word.ends_with('s') && !["ss", "us", "is"].iter().any(|e| word.ends_with(e)) {
        return word[..len - 1].to_string();
    }
    word
}

/// Searchable words of a text: its split words, plus each camelCase word whole (`CronJob` → cron, job, cronjob).
fn search_words(text: &str) -> Vec<String> {
    let mut words = split_words(text);
    // `/[A-Za-z0-9]*[a-z0-9][A-Z][A-Za-z0-9]*/g`: every alphanumeric run with a case change, whole.
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let run = &bytes[start..i];
        if run
            .windows(2)
            .any(|w| lower_or_digit(w[0] as char) && w[1].is_ascii_uppercase())
        {
            words.push(String::from_utf8_lossy(run).to_ascii_lowercase());
        }
    }
    words.into_iter().map(stem).collect()
}

/// For each word, the tools containing it and their field-weighted, length-normalized term frequency.
pub(super) struct WordIndex {
    postings: HashMap<String, (Vec<usize>, Vec<f32>)>,
    documents: usize,
    /// Sorted indexed words, for partial-word matching.
    words: Vec<String>,
}

fn build_word_index(index: &[SearchEntry]) -> WordIndex {
    let mut cache: HashMap<&str, Vec<String>> = HashMap::new();
    let fields: Vec<[Vec<String>; 5]> = index
        .iter()
        .map(|entry| {
            entry.texts.each_ref().map(|texts| {
                texts
                    .iter()
                    .flat_map(|text| {
                        cache
                            .entry(text.as_str())
                            .or_insert_with(|| search_words(text))
                            .clone()
                    })
                    .collect()
            })
        })
        .collect();
    let average: [f64; 5] = std::array::from_fn(|field| {
        let total: usize = fields.iter().map(|entry| entry[field].len()).sum();
        let average = total as f64 / index.len() as f64;
        if average == 0.0 || average.is_nan() {
            1.0
        } else {
            average
        }
    });
    let mut postings: HashMap<String, (Vec<usize>, Vec<f32>)> = HashMap::new();
    for (position, entry) in fields.iter().enumerate() {
        let mut weights: indexmap::IndexMap<&str, f64> = indexmap::IndexMap::new();
        for field in 0..5 {
            let weight = FIELD_WEIGHTS[field]
                / (1.0 - LENGTH_NORMALIZATION
                    + (LENGTH_NORMALIZATION * entry[field].len() as f64) / average[field]);
            for word in &entry[field] {
                *weights.entry(word.as_str()).or_insert(0.0) += weight;
            }
        }
        for (word, weight) in weights {
            let posting = postings.entry(word.to_string()).or_default();
            posting.0.push(position);
            posting.1.push(weight as f32);
        }
    }
    let mut words: Vec<String> = postings.keys().cloned().collect();
    words.sort_by(|a, b| compare_text(a, b));
    WordIndex {
        postings,
        documents: index.len(),
        words,
    }
}

/// Indexed words longer than a 4+ letter query word that start with it.
fn prefix_matches<'a>(words: &'a WordIndex, term: &str) -> Vec<(&'a str, f64)> {
    if term.encode_utf16().count() < 4 {
        return Vec::new();
    }
    let low = words
        .words
        .partition_point(|w| compare_text(w, term).is_lt());
    words.words[low..]
        .iter()
        .take_while(|w| w.starts_with(term))
        .filter(|w| w.as_str() != term)
        .map(|w| (w.as_str(), PREFIX_WEIGHT))
        .collect()
}

impl Prepared {
    /// `rank(entries, query, index)`: the entries matching the query by BM25 score, best first (ties by path), or
    /// every entry by path for a query without words.
    pub(super) fn rank<'a>(
        &'a self,
        entries: &[&'a SearchEntry],
        query: &str,
    ) -> Vec<&'a SearchEntry> {
        let terms = search_words(query);
        if terms.is_empty() {
            let mut sorted = entries.to_vec();
            sorted.sort_by(|l, r| compare_text(&l.description.path, &r.description.path));
            return sorted;
        }
        let index = self.search_index();
        let words = self.words.get_or_init(|| build_word_index(index));
        let allowed: Option<std::collections::HashSet<usize>> =
            (entries.len() != index.len()).then(|| entries.iter().map(|e| e.position).collect());
        let mut scores: indexmap::IndexMap<usize, f64> = indexmap::IndexMap::new();
        for term in &terms {
            // Each tool counts a query word once, through its best-scoring match.
            let mut best: indexmap::IndexMap<usize, f64> = indexmap::IndexMap::new();
            let candidates =
                std::iter::once((term.as_str(), 1.0)).chain(prefix_matches(words, term));
            for (word, factor) in candidates {
                let Some((positions, weights)) = words.postings.get(word) else {
                    continue;
                };
                let n = positions.len() as f64;
                let idf = (1.0 + (words.documents as f64 - n + 0.5) / (n + 0.5)).ln();
                for (i, &position) in positions.iter().enumerate() {
                    if let Some(allowed) = &allowed
                        && !allowed.contains(&position)
                    {
                        continue;
                    }
                    let weight = weights[i] as f64;
                    let score = (factor * idf * weight * (K1 + 1.0)) / (weight + K1);
                    if score > best.get(&position).copied().unwrap_or(0.0) {
                        best.insert(position, score);
                    }
                }
            }
            for (position, score) in best {
                *scores.entry(position).or_insert(0.0) += score;
            }
        }
        let mut ranked: Vec<(&SearchEntry, f64)> = scores
            .into_iter()
            .map(|(position, score)| {
                let entry = &index[position];
                (
                    entry,
                    score * (1.0 + BREVITY_BOOST / entry.name_length.max(1) as f64),
                )
            })
            .collect();
        ranked.sort_by(|(l, ls), (r, rs)| {
            rs.partial_cmp(ls)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| compare_text(&l.description.path, &r.description.path))
        });
        ranked.into_iter().map(|(e, _)| e).collect()
    }

    pub(super) fn exact_lookup(&self) -> &ExactLookup {
        self.exact.get_or_init(|| {
            let mut lookup = ExactLookup::default();
            for (position, entry) in self.search_index().iter().enumerate() {
                lookup
                    .paths
                    .entry(entry.description.path.clone())
                    .or_insert(position);
                lookup
                    .expressions
                    .entry(tool_expression(&entry.description.path))
                    .or_insert(position);
            }
            lookup
        })
    }
}
