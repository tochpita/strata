//! Just enough of CREATE TABLE to know a table's columns: their names in any of SQLite's four quoting
//! styles, declared types, the INTEGER PRIMARY KEY (stored as the rowid), the primary key of WITHOUT ROWID
//! tables. Not a SQL parser.

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub typ: String,
}

#[derive(Debug, Clone)]
pub struct TableDef {
    pub columns: Vec<Column>,
    /// Index of the INTEGER PRIMARY KEY column, which is stored as the rowid (and as NULL in the record).
    pub ipk: Option<usize>,
    pub without_rowid: bool,
    /// Primary key columns, in key order (from a table constraint, or a single column's PRIMARY KEY).
    pub pk: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

/// Column affinity from the declared type, by SQLite's rules.
pub fn affinity(typ: &str) -> Affinity {
    let t = typ.to_ascii_uppercase();
    if t.contains("INT") {
        Affinity::Integer
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Affinity::Text
    } else if t.contains("BLOB") || t.is_empty() {
        Affinity::Blob
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Does `s` (from char index `i`) start with the given words, separated by whitespace, case-insensitively,
/// with a word boundary after the last one? Returns the index after the match.
fn words_at(s: &[char], mut i: usize, words: &[&str]) -> Option<usize> {
    for (k, w) in words.iter().enumerate() {
        if k > 0 {
            let start = i;
            while i < s.len() && s[i].is_whitespace() {
                i += 1;
            }
            if i == start {
                return None;
            }
        }
        for wc in w.chars() {
            if i >= s.len() || s[i].to_ascii_lowercase() != wc {
                return None;
            }
            i += 1;
        }
    }
    if i < s.len() && is_word(s[i]) {
        return None;
    }
    Some(i)
}

/// Find the words anywhere in `s` at a word boundary; returns (start, end).
fn find_words(s: &[char], words: &[&str]) -> Option<(usize, usize)> {
    (0..s.len()).find_map(|i| {
        if i > 0 && is_word(s[i - 1]) {
            return None;
        }
        words_at(s, i, words).map(|e| (i, e))
    })
}

/// Read an identifier at the start of `s`, in any quoting style. Returns (name, rest).
pub fn ident(s: &str) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    let close = match chars.first() {
        Some('"') => Some('"'),
        Some('`') => Some('`'),
        Some('[') => Some(']'),
        Some('\'') => Some('\''),
        _ => None,
    };
    if let Some(close) = close {
        let mut i = 1;
        let mut name = String::new();
        while i < chars.len() {
            if chars[i] == close {
                if close != ']' && chars.get(i + 1) == Some(&close) {
                    name.push(close);
                    i += 2;
                    continue;
                }
                break;
            }
            name.push(chars[i]);
            i += 1;
        }
        return (name, chars[(i + 1).min(chars.len())..].iter().collect());
    }
    let end = chars.iter().position(|c| c.is_whitespace() || *c == '(').unwrap_or(chars.len());
    (chars[..end].iter().collect(), chars[end..].iter().collect())
}

/// Split the top-level definitions between the first "(" and its matching ")".
fn split_definitions(sql: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = sql.chars().collect();
    let open = chars.iter().position(|&c| c == '(')?;
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut i = open + 1;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                if chars.get(i + 1) == Some(&q) && q != ']' {
                    cur.push(q);
                    i += 1;
                } else {
                    quote = None;
                }
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '[' => {
                quote = Some(']');
                cur.push(ch);
            }
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                if depth == 0 {
                    parts.push(cur);
                    return Some(parts);
                }
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            '-' if chars.get(i + 1) == Some(&'-') => {
                // SQL comment to end of line.
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                cur.push(' ');
            }
            _ => cur.push(ch),
        }
        i += 1;
    }
    parts.push(cur);
    Some(parts)
}

const TYPE_STOP: [&str; 12] = ["primary", "not", "null", "default", "unique", "check", "references", "collate", "generated", "as", "constraint", "("];

/// The declared type: the shortest run of words before a constraint keyword, "(" or the end.
fn declared_type(rest: &str) -> String {
    let s: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < s.len() && s[i].is_whitespace() {
        i += 1;
    }
    let start = i;
    if start >= s.len() || !(s[start].is_ascii_alphabetic() || s[start] == '_') {
        return String::new();
    }
    let mut j = start + 1;
    loop {
        // Lookahead at j: optional whitespace, then the end, "(" or a constraint keyword.
        let mut k = j;
        while k < s.len() && s[k].is_whitespace() {
            k += 1;
        }
        let stop = k >= s.len()
            || TYPE_STOP.iter().any(|w| {
                let wc: Vec<char> = w.chars().collect();
                k + wc.len() <= s.len() && s[k..k + wc.len()].iter().zip(&wc).all(|(a, b)| a.to_ascii_lowercase() == *b)
            });
        if stop {
            return s[start..j].iter().collect::<String>().trim().to_string();
        }
        if j >= s.len() || !(is_word(s[j]) || s[j].is_whitespace()) {
            return String::new();
        }
        j += 1;
    }
}

pub fn parse_columns(sql: &str) -> Option<TableDef> {
    let parts = split_definitions(sql)?;
    let mut columns = Vec::new();
    let mut ipk = None;
    let mut table_pk: Option<Vec<String>> = None;
    let mut column_pk: Option<String> = None;
    for raw in &parts {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let c: Vec<char> = s.chars().collect();
        let constraint = words_at(&c, 0, &["constraint"]).is_some()
            || words_at(&c, 0, &["primary", "key"]).is_some()
            || words_at(&c, 0, &["unique"]).is_some()
            || words_at(&c, 0, &["check"]).is_some()
            || words_at(&c, 0, &["foreign", "key"]).is_some();
        if constraint {
            // [CONSTRAINT name] PRIMARY KEY (a, b, ...)
            let mut i = 0;
            if let Some(e) = words_at(&c, 0, &["constraint"]) {
                i = e;
                while i < c.len() && c[i].is_whitespace() {
                    i += 1;
                }
                while i < c.len() && !c[i].is_whitespace() {
                    i += 1;
                }
                while i < c.len() && c[i].is_whitespace() {
                    i += 1;
                }
            }
            if let Some(mut e) = words_at(&c, i, &["primary", "key"]) {
                while e < c.len() && c[e].is_whitespace() {
                    e += 1;
                }
                if c.get(e) == Some(&'(') {
                    let inner: String = c[e + 1..].iter().take_while(|&&x| x != ')').collect();
                    table_pk = Some(
                        inner
                            .split(',')
                            .map(|x| {
                                let first = x.trim().split_whitespace().next().unwrap_or("");
                                ident(first).0
                            })
                            .collect(),
                    );
                }
            }
            continue;
        }
        let (name, rest) = ident(s);
        let typ = declared_type(&rest);
        let rc: Vec<char> = rest.chars().collect();
        let pk = find_words(&rc, &["primary", "key"]);
        if let Some((_, e)) = pk {
            column_pk.get_or_insert_with(|| name.clone());
            // "INTEGER PRIMARY KEY DESC" is not a rowid alias.
            let mut k = e;
            while k < rc.len() && rc[k].is_whitespace() {
                k += 1;
            }
            let desc = k > e && rc[k..].iter().take(4).collect::<String>().to_ascii_lowercase() == "desc";
            if typ.eq_ignore_ascii_case("integer") && !desc {
                ipk = Some(columns.len());
            }
        }
        columns.push(Column { name, typ });
    }
    if ipk.is_none() {
        if let Some(pk) = &table_pk {
            if pk.len() == 1 {
                if let Some(k) = columns.iter().position(|c| c.name.eq_ignore_ascii_case(&pk[0])) {
                    if columns[k].typ.eq_ignore_ascii_case("integer") {
                        ipk = Some(k);
                    }
                }
            }
        }
    }
    let tail: Vec<char> = match sql.rfind(')') {
        Some(i) => sql[i..].chars().collect(),
        None => Vec::new(),
    };
    let without_rowid = find_words(&tail, &["without", "rowid"]).is_some();
    let pk = table_pk.or(column_pk.map(|c| vec![c])).unwrap_or_default();
    Some(TableDef { columns, ipk: if without_rowid { None } else { ipk }, without_rowid, pk })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn columns() {
        let t = parse_columns("CREATE TABLE \"we\"\"ird\" (\"a b\" INTEGER PRIMARY KEY, [c] VARCHAR(20) NOT NULL, `d` TEXT, e, price DECIMAL(10,2), UNIQUE(c))").unwrap();
        let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a b", "c", "d", "e", "price"]);
        assert_eq!(t.columns[1].typ, "VARCHAR");
        assert_eq!(t.columns[4].typ, "DECIMAL");
        assert_eq!(t.ipk, Some(0));
        let w = parse_columns("CREATE TABLE x (a TEXT, b INT, PRIMARY KEY (b, a)) WITHOUT ROWID").unwrap();
        assert!(w.without_rowid);
        assert_eq!(w.pk, ["b", "a"]);
        assert_eq!(parse_columns("CREATE TABLE y (id INTEGER PRIMARY KEY DESC, v)").unwrap().ipk, None);
        assert_eq!(parse_columns("CREATE TABLE z (id integer, v, primary key (id))").unwrap().ipk, Some(0));
    }
}
