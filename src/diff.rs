//! Compare two databases (two snapshots of the same app's database, say): which tables appeared or
//! disappeared, whose definition changed, and which rows were added, removed or changed.

use std::collections::BTreeSet;

use crate::format::{Result, Value};
use crate::{rows_by_key, Db};

#[derive(Debug, Clone, Default)]
pub struct TableDiff {
    pub table: String,
    pub columns: Vec<String>,
    pub added: Vec<(Option<i64>, Vec<Value>)>,
    pub removed: Vec<(Option<i64>, Vec<Value>)>,
    /// (rowid, before, after)
    pub changed: Vec<(Option<i64>, Vec<Value>, Vec<Value>)>,
    pub unchanged: usize,
    pub schema_changed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Diff {
    pub only_in_a: Vec<String>,
    pub only_in_b: Vec<String>,
    pub tables: Vec<TableDiff>,
    pub problems: Vec<String>,
}

pub fn diff(a: &Db, b: &Db) -> Result<Diff> {
    let names_a: BTreeSet<&str> = a.tables().filter(|t| !t.is_virtual && t.rootpage > 0).map(|t| t.name.as_str()).collect();
    let names_b: BTreeSet<&str> = b.tables().filter(|t| !t.is_virtual && t.rootpage > 0).map(|t| t.name.as_str()).collect();
    let mut d = Diff {
        only_in_a: names_a.difference(&names_b).map(|s| s.to_string()).collect(),
        only_in_b: names_b.difference(&names_a).map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let (pa, pb) = (a.pages(), b.pages());
    for name in names_a.intersection(&names_b) {
        let (ta, tb) = (a.table(name).unwrap(), b.table(name).unwrap());
        let (ra, rb) = match (rows_by_key(&pa, ta), rows_by_key(&pb, tb)) {
            (Ok(x), Ok(y)) => (x, y),
            (Err(e), _) | (_, Err(e)) => {
                d.problems.push(format!("{name}: {e}"));
                continue;
            }
        };
        let mut td = TableDiff {
            table: name.to_string(),
            columns: tb.columns().iter().map(|c| c.name.clone()).collect(),
            schema_changed: ta.sql != tb.sql,
            ..Default::default()
        };
        let mut keys: Vec<&String> = ra.keys().chain(rb.keys().filter(|k| !ra.contains_key(*k))).collect();
        keys.sort_by(|x, y| match (x.parse::<i64>(), y.parse::<i64>()) {
            (Ok(p), Ok(q)) => p.cmp(&q),
            _ => x.cmp(y),
        });
        for k in keys {
            match (ra.get(k), rb.get(k)) {
                (Some((id, v)), None) => td.removed.push((*id, v.clone())),
                (None, Some((id, v))) => td.added.push((*id, v.clone())),
                (Some((id, v)), Some((_, w))) => {
                    if v != w {
                        td.changed.push((*id, v.clone(), w.clone()));
                    } else {
                        td.unchanged += 1;
                    }
                }
                _ => {}
            }
        }
        d.tables.push(td);
    }
    Ok(d)
}
