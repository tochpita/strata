//! `strata`: look inside a SQLite file from the command line.

use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use strata::{json, Db, Value};

const HELP: &str = "\
strata: read SQLite files down to the last byte. Read-only; never writes to a database.

USAGE:
    strata <file.db> [COMMAND] [OPTIONS]

COMMANDS:
    info               Header, tables and row counts (default)
    tables             List tables, indexes, views and triggers
    dump <table>       Print a table as CSV (or --json)
    space              What takes up space, per table and index
    recover            Rows recovered from free space: deleted rows, old versions, dropped tables
    history            Row-level changes in each transaction of the write-ahead log
    diff <other.db>    Tables and rows that differ between two databases
    page <n>           Byte layout of one page

OPTIONS:
    --wal <file>       Use this WAL file (default: <file.db>-wal if it exists)
    --no-wal           Ignore the WAL file
    --json             JSON output
    --csv <dir>        recover: write one CSV file per table into <dir>
    -h, --help         Show this help
    -V, --version      Show the version

EXAMPLES:
    strata app.db recover
    strata app.db history --json > changes.json
    strata before.db diff after.db
";

struct Opts {
    json: bool,
    csv_dir: Option<PathBuf>,
    wal: Option<PathBuf>,
    no_wal: bool,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("strata {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let mut opts = Opts { json: false, csv_dir: None, wal: None, no_wal: false };
    let mut pos = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => opts.json = true,
            "--no-wal" => opts.no_wal = true,
            "--wal" => opts.wal = it.next().map(PathBuf::from),
            "--csv" => opts.csv_dir = it.next().map(PathBuf::from),
            _ if a.starts_with("--") => return fail(&format!("Unknown option {a}. See strata --help.")),
            _ => pos.push(a),
        }
    }
    match run(&pos, &opts) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (`strata … | head`): stop quietly, like other command-line tools.
        Err(e) if e == BROKEN_PIPE => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("strata: {msg}");
    ExitCode::FAILURE
}

fn open(path: &Path, opts: &Opts) -> Result<Db, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let wal_path = match (&opts.wal, opts.no_wal) {
        (_, true) => None,
        (Some(w), _) => Some(w.clone()),
        (None, _) => {
            let mut w = path.as_os_str().to_owned();
            w.push("-wal");
            let w = PathBuf::from(w);
            w.exists().then_some(w)
        }
    };
    let wal = match &wal_path {
        Some(w) => Some(std::fs::read(w).map_err(|e| format!("{}: {e}", w.display()))?),
        None => None,
    };
    Db::open(bytes, wal).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(pos: &[String], opts: &Opts) -> Result<(), String> {
    let path = Path::new(&pos[0]);
    let db = open(path, opts)?;
    let cmd = pos.get(1).map(|s| s.as_str()).unwrap_or("info");
    let arg = pos.get(2);
    let out = io::stdout();
    let mut o = BufWriter::new(out.lock());
    let r = match cmd {
        "info" => info(&mut o, &db, path, opts),
        "tables" => tables(&mut o, &db, opts),
        "dump" => match arg {
            Some(t) => dump(&mut o, &db, t, opts),
            None => return Err("dump needs a table name.".into()),
        },
        "space" => space(&mut o, &db, opts),
        "recover" => recover(&mut o, &db, opts),
        "history" => history(&mut o, &db, opts),
        "diff" => match arg {
            Some(other) => {
                let b = open(Path::new(other), opts)?;
                diff(&mut o, &db, &b, opts)
            }
            None => return Err("diff needs a second database.".into()),
        },
        "page" => match arg.and_then(|a| a.parse::<u32>().ok()) {
            Some(n) => page(&mut o, &db, n, opts),
            None => return Err("page needs a page number.".into()),
        },
        _ => return Err(format!("Unknown command {cmd}. See strata --help.")),
    };
    r.and_then(|_| o.flush().map_err(w))
}

type Out<'a> = BufWriter<io::StdoutLock<'a>>;
type R = Result<(), String>;

const BROKEN_PIPE: &str = "\0broken pipe";

fn w(e: io::Error) -> String {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return BROKEN_PIPE.to_string();
    }
    e.to_string()
}

fn bytes(n: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", units[u]) }
}

fn show(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Int(i) => i.to_string(),
        Value::Real(f) => format!("{f}"),
        Value::Text(s) => {
            let one_line: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            if one_line.chars().count() > 60 { format!("{}…", one_line.chars().take(60).collect::<String>()) } else { one_line }
        }
        Value::Blob(b) => format!("<blob {} B>", b.len()),
    }
}

fn csv_field(v: &Value) -> String {
    let s = match v {
        Value::Null => return String::new(),
        Value::Blob(b) => return b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Real(f) => format!("{f}"),
        Value::Int(i) => return i.to_string(),
        Value::Text(s) => s.clone(),
    };
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

fn csv_line(o: &mut impl Write, fields: &[String]) -> io::Result<()> {
    writeln!(o, "{}", fields.join(","))
}

fn info(o: &mut Out, db: &Db, path: &Path, opts: &Opts) -> R {
    if opts.json {
        return writeln!(o, "{{\"header\":{},\"schema\":{}}}", json::header(&db.header, db.wal.as_ref()), json::schema(db)).map_err(w);
    }
    let h = &db.header;
    writeln!(o, "{}", path.display()).map_err(w)?;
    writeln!(o, "  {} pages of {} ({}), {}, SQLite {}", h.page_count, bytes(h.page_size as f64), bytes((h.page_count as usize * h.page_size) as f64), h.encoding.name(), h.sqlite_version).map_err(w)?;
    writeln!(o, "  free pages: {}   journal: {}   auto-vacuum: {}   user_version: {}", h.freelist_count, if h.wal_mode { "WAL" } else { "rollback" }, if h.auto_vacuum { "on" } else { "off" }, h.user_version).map_err(w)?;
    if let Some(wl) = &db.wal {
        use strata::wal::FrameState::*;
        writeln!(o, "  WAL: {} frames, {} committed transactions applied, {} uncommitted frames, {} stale frames", wl.frames.len(), wl.transactions, wl.count(Uncommitted), wl.count(Stale)).map_err(w)?;
    }
    writeln!(o).map_err(w)?;
    for t in db.tables() {
        let n = if t.is_virtual { "virtual".to_string() } else { db.table_rows(&t.name).map(|r| format!("{} rows", r.len())).unwrap_or_else(|e| format!("error: {e}")) };
        let cols: Vec<&str> = t.columns().iter().map(|c| c.name.as_str()).collect();
        writeln!(o, "  {:<28} {:>12}   ({})", t.name, n, cols.join(", ")).map_err(w)?;
    }
    Ok(())
}

fn tables(o: &mut Out, db: &Db, opts: &Opts) -> R {
    if opts.json {
        return writeln!(o, "{}", json::schema(db)).map_err(w);
    }
    for s in &db.schema {
        writeln!(o, "{:<8} {:<30} root {:<6} {}", s.typ, s.name, s.rootpage, s.sql.as_deref().unwrap_or("").replace('\n', " ")).map_err(w)?;
    }
    Ok(())
}

fn dump(o: &mut Out, db: &Db, table: &str, opts: &Opts) -> R {
    if opts.json {
        return writeln!(o, "{}", json::rows(db, table).map_err(|e| e.0)?).map_err(w);
    }
    let t = db.table(table).ok_or_else(|| format!("No table named {table}."))?;
    let cols: Vec<String> = t.columns().iter().map(|c| c.name.clone()).collect();
    csv_line(o, &cols).map_err(w)?;
    let mut res = Ok(());
    db.for_each_table_row(t, &mut |r| {
        if res.is_ok() {
            res = csv_line(o, &r.values.iter().map(csv_field).collect::<Vec<_>>());
        }
    })
    .map_err(|e| e.0)?;
    res.map_err(w)
}

fn space(o: &mut Out, db: &Db, opts: &Opts) -> R {
    let m = db.page_map();
    if opts.json {
        return writeln!(o, "{}", json::page_map(m)).map_err(w);
    }
    let ps = db.header.page_size as f64;
    let total = db.header.page_count as f64 * ps;
    let mut objs: Vec<_> = m.objects.iter().collect();
    objs.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    writeln!(o, "{:<32} {:>10} {:>7} {:>10} {:>10} {:>10}", "object", "size", "share", "payload", "overhead", "unused").map_err(w)?;
    for s in objs {
        writeln!(o, "{:<32} {:>10} {:>6.1}% {:>10} {:>10} {:>10}", format!("{}{}", s.name, if s.typ == "index" { " (index)" } else { "" }), bytes(s.bytes as f64), s.bytes as f64 * 100.0 / total, bytes(s.payload as f64), bytes(s.overhead as f64), bytes(s.unused as f64)).map_err(w)?;
    }
    if m.free.pages > 0 {
        writeln!(o, "{:<32} {:>10} {:>6.1}%   VACUUM would reclaim this", "(free pages)", bytes(m.free.pages as f64 * ps), m.free.pages as f64 * ps * 100.0 / total).map_err(w)?;
    }
    for p in &m.problems {
        writeln!(o, "problem: {p}").map_err(w)?;
    }
    Ok(())
}

fn recover(o: &mut Out, db: &Db, opts: &Opts) -> R {
    let c = db.carve();
    if opts.json {
        return writeln!(o, "{}", json::carved(&c)).map_err(w);
    }
    let mut groups: Vec<(String, Vec<&strata::carve::Found>)> = Vec::new();
    for f in &c.found {
        match groups.iter_mut().find(|g| g.0 == f.table) {
            Some(g) => g.1.push(f),
            None => groups.push((f.table.clone(), vec![f])),
        }
    }
    let columns = |name: &str| -> Vec<String> {
        if let Some(t) = db.table(name) {
            return t.columns().iter().map(|c| c.name.clone()).collect();
        }
        if let Some(d) = c.dropped_tables.iter().find(|d| d.name == name) {
            return d.columns.iter().map(|c| c.name.clone()).collect();
        }
        if name == "sqlite_schema" {
            return ["type", "name", "tbl_name", "rootpage", "sql"].iter().map(|s| s.to_string()).collect();
        }
        Vec::new()
    };
    if let Some(dir) = &opts.csv_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for (name, rows) in &groups {
            let safe: String = name.chars().map(|ch| if ch.is_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' }).collect();
            let file = dir.join(format!("{safe}.csv"));
            let mut f = BufWriter::new(std::fs::File::create(&file).map_err(|e| format!("{}: {e}", file.display()))?);
            let mut head = columns(name);
            head.extend(["_page".to_string(), "_offset".to_string(), "_where".to_string()]);
            csv_line(&mut f, &head).map_err(w)?;
            for r in rows {
                let mut fields: Vec<String> = r.values.iter().map(csv_field).collect();
                fields.extend([r.page.to_string(), r.offset.to_string(), csv_field(&Value::Text(r.location.clone()))]);
                csv_line(&mut f, &fields).map_err(w)?;
            }
            writeln!(o, "{:>8} rows  {}", rows.len(), file.display()).map_err(w)?;
        }
        return Ok(());
    }
    writeln!(o, "{} records recovered from free space.", c.found.len()).map_err(w)?;
    for d in &c.dropped_tables {
        writeln!(o, "Dropped table recovered: {}\n  {}", d.original_name, d.sql.replace('\n', " ")).map_err(w)?;
    }
    for (name, rows) in &groups {
        writeln!(o, "\n── {} · {} recovered", name, rows.len()).map_err(w)?;
        let cols = columns(name);
        if !cols.is_empty() {
            writeln!(o, "   {}", cols.join(" | ")).map_err(w)?;
        }
        for r in rows.iter().take(50) {
            writeln!(o, "   {}   [page {}, {}]", r.values.iter().map(show).collect::<Vec<_>>().join(" | "), r.page, r.location).map_err(w)?;
        }
        if rows.len() > 50 {
            writeln!(o, "   … {} more (use --csv <dir> or --json for all)", rows.len() - 50).map_err(w)?;
        }
    }
    Ok(())
}

fn history(o: &mut Out, db: &Db, opts: &Opts) -> R {
    let h = db.history().map_err(|e| e.0)?;
    if opts.json {
        return writeln!(o, "{}", json::history(&h)).map_err(w);
    }
    if db.wal.is_none() {
        writeln!(o, "No WAL file. History is read from the -wal file next to the database (or --wal <file>).").map_err(w)?;
        return Ok(());
    }
    writeln!(o, "{} committed transactions in the WAL ({} uncommitted frames, {} stale frames).", h.transactions.len(), h.uncommitted_frames, h.stale_frames).map_err(w)?;
    for t in &h.transactions {
        writeln!(o, "\nTransaction {} · {} pages written · {} row changes", t.number, t.frames, t.changes.len() + t.more).map_err(w)?;
        for n in &t.created {
            writeln!(o, "  CREATE TABLE {n}").map_err(w)?;
        }
        for n in &t.dropped {
            writeln!(o, "  DROP TABLE {n}").map_err(w)?;
        }
        for c in t.changes.iter().take(200) {
            let id = c.rowid.map(|r| format!(" rowid {r}")).unwrap_or_default();
            let vals = |v: &Option<Vec<Value>>| v.as_ref().map(|v| v.iter().map(show).collect::<Vec<_>>().join(" | ")).unwrap_or_default();
            match c.op {
                "insert" => writeln!(o, "  + {}{}: {}", c.table, id, vals(&c.new)),
                "delete" => writeln!(o, "  - {}{}: {}", c.table, id, vals(&c.old)),
                _ => writeln!(o, "  ~ {}{}: {}  →  {}", c.table, id, vals(&c.old), vals(&c.new)),
            }
            .map_err(w)?;
        }
        if t.changes.len() + t.more > 200 {
            writeln!(o, "  … {} more", t.changes.len() + t.more - 200).map_err(w)?;
        }
    }
    for p in &h.problems {
        writeln!(o, "problem: {p}").map_err(w)?;
    }
    Ok(())
}

fn diff(o: &mut Out, a: &Db, b: &Db, opts: &Opts) -> R {
    let d = strata::diff::diff(a, b).map_err(|e| e.0)?;
    if opts.json {
        return writeln!(o, "{}", json::diff(&d)).map_err(w);
    }
    for t in &d.only_in_a {
        writeln!(o, "- table {t} (only in the first database)").map_err(w)?;
    }
    for t in &d.only_in_b {
        writeln!(o, "+ table {t} (only in the second database)").map_err(w)?;
    }
    for t in &d.tables {
        if t.added.is_empty() && t.removed.is_empty() && t.changed.is_empty() && !t.schema_changed {
            continue;
        }
        writeln!(o, "\n{}: {} added, {} removed, {} changed, {} unchanged{}", t.table, t.added.len(), t.removed.len(), t.changed.len(), t.unchanged, if t.schema_changed { " (definition changed)" } else { "" }).map_err(w)?;
        let line = |v: &[Value]| v.iter().map(show).collect::<Vec<_>>().join(" | ");
        for (_, v) in t.removed.iter().take(100) {
            writeln!(o, "  - {}", line(v)).map_err(w)?;
        }
        for (_, v) in t.added.iter().take(100) {
            writeln!(o, "  + {}", line(v)).map_err(w)?;
        }
        for (_, x, y) in t.changed.iter().take(100) {
            writeln!(o, "  ~ {}\n    → {}", line(x), line(y)).map_err(w)?;
        }
    }
    Ok(())
}

fn page(o: &mut Out, db: &Db, n: u32, opts: &Opts) -> R {
    let l = db.layout(n).map_err(|e| e.0)?;
    if opts.json {
        return writeln!(o, "{}", json::layout(&l)).map_err(w);
    }
    writeln!(o, "Page {} · {}{}", n, l.role, l.owner.as_deref().map(|s| format!(" of {s}")).unwrap_or_default()).map_err(w)?;
    for r in &l.regions {
        let extra = r
            .cell
            .and_then(|i| l.cells.get(i))
            .and_then(|c| c.record.as_ref())
            .map(|rec| format!("  {}", rec.values.iter().map(show).collect::<Vec<_>>().join(" | ")))
            .unwrap_or_default();
        writeln!(o, "  {:>5}–{:<5} {:>6} B  {}{}", r.from, r.to - 1, r.to - r.from, r.label, extra).map_err(w)?;
    }
    Ok(())
}
