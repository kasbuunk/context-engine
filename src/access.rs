//! Read access (SPEC §2.7): who may read an artifact, decided at read time.
//!
//! Nothing about people lives in the store. A policy file outside it gives
//! every label its readers and maps specs to labels; a caller names its
//! readers (the people in a chat room, say). An artifact is visible when
//! every reader may read every label it carries.
//!
//! Labels follow provenance: an artifact carries its own label (the first
//! rule matching its spec) plus the labels of every source it rests on
//! through `subject` and `context` edges, so a synthesis is as private as
//! the most private thing it was made from. A source no rule matches, and a
//! synthesis with neither a match nor a source below it, get `default`.
//! Unknown labels have no readers: the policy fails closed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::Result;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// label → who may read it.
    labels: BTreeMap<String, BTreeSet<String>>,
    /// First match wins.
    #[serde(default)]
    rules: Vec<Rule>,
    /// For a source no rule matches.
    default: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    /// Spec fields that must all be equal; a string ending in `*` matches
    /// as a prefix.
    #[serde(rename = "match")]
    when: Map<String, Value>,
    label: String,
}

impl Rule {
    fn matches(&self, spec: &Value) -> bool {
        self.when.iter().all(|(k, want)| match (want, spec.get(k)) {
            (Value::String(w), Some(Value::String(got))) => match w.strip_suffix('*') {
                Some(prefix) => got.starts_with(prefix),
                None => got == w,
            },
            (w, Some(got)) => w == got,
            (_, None) => false,
        })
    }
}

impl Policy {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("policy {}: {e}", path.display()))?;
        let p: Policy = serde_json::from_str(&raw)
            .map_err(|e| format!("policy {}: {e}", path.display()))?;
        Ok(p)
    }

    fn label(&self, spec: &Value) -> Option<&str> {
        self.rules
            .iter()
            .find(|r| r.matches(spec))
            .map(|r| r.label.as_str())
    }
}

pub struct Access {
    policy: Policy,
    readers: BTreeSet<String>,
    seen: RefCell<HashMap<String, bool>>,
}

impl Access {
    pub fn new(policy: Policy, readers: &str) -> Result<Self> {
        let readers: BTreeSet<String> = readers
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if readers.is_empty() {
            bail!("--readers names nobody");
        }
        Ok(Access {
            policy,
            readers,
            seen: RefCell::new(HashMap::new()),
        })
    }

    fn may(&self, label: &str) -> bool {
        self.policy
            .labels
            .get(label)
            .is_some_and(|r| self.readers.is_subset(r))
    }

    /// The labels `h` carries: its own and those of everything upstream.
    pub fn labels(&self, conn: &Connection, h: &str) -> Result<BTreeSet<String>> {
        let mut stmt = conn.prepare_cached(
            "WITH RECURSIVE up(hash) AS (
               SELECT ?1
               UNION
               SELECT e.to_hash FROM edges e JOIN up u ON e.from_hash = u.hash
               WHERE e.role IN ('subject','context'))
             SELECT a.hash, a.kind, a.spec FROM up JOIN artifacts a USING (hash)",
        )?;
        let rows = stmt.query_map([h], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut labels = BTreeSet::new();
        for row in rows {
            let (_hash, kind, spec) = row?;
            let spec: Value = serde_json::from_str(&spec)?;
            let own = self.policy.label(&spec);
            if kind == "source" {
                labels.insert(own.unwrap_or(&self.policy.default).to_string());
            } else if let Some(l) = own {
                labels.insert(l.to_string());
            }
        }
        // Only a synthesis with no rule match and no source below it.
        if labels.is_empty() {
            labels.insert(self.policy.default.clone());
        }
        Ok(labels)
    }

    pub fn visible(&self, conn: &Connection, h: &str) -> Result<bool> {
        if let Some(&v) = self.seen.borrow().get(h) {
            return Ok(v);
        }
        let v = self.labels(conn, h)?.iter().all(|l| self.may(l));
        self.seen.borrow_mut().insert(h.to_string(), v);
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rule_matches_exact_and_prefix() {
        let r: Rule = serde_json::from_value(json!(
            {"match": {"type": "git-file", "path": "ai/rooms/koekoek/*"}, "label": "household"}
        ))
        .unwrap();
        assert!(r.matches(&json!({"type": "git-file", "path": "ai/rooms/koekoek/x.md"})));
        assert!(!r.matches(&json!({"type": "git-file", "path": "ai/rooms/life/x.md"})));
        assert!(!r.matches(&json!({"type": "git-file"})));
    }
}
