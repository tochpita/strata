//! Who owns every page, what role it plays, and where the bytes go: payload, overhead, or unused.

use crate::format::{be16, be32, err, BtreeHeader, Cell, RecordInfo, Result};
use crate::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    TableInterior,
    TableLeaf,
    IndexInterior,
    IndexLeaf,
    Overflow,
    FreelistTrunk,
    FreelistLeaf,
    PointerMap,
    LockByte,
    Unreferenced,
}
impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::TableInterior => "table interior",
            Role::TableLeaf => "table leaf",
            Role::IndexInterior => "index interior",
            Role::IndexLeaf => "index leaf",
            Role::Overflow => "overflow",
            Role::FreelistTrunk => "freelist trunk",
            Role::FreelistLeaf => "freelist leaf",
            Role::PointerMap => "pointer map",
            Role::LockByte => "lock byte",
            Role::Unreferenced => "unreferenced",
        }
    }
    fn of(h: &BtreeHeader) -> Role {
        match h.typ {
            2 => Role::IndexInterior,
            5 => Role::TableInterior,
            10 => Role::IndexLeaf,
            _ => Role::TableLeaf,
        }
    }
    pub fn is_btree(self) -> bool {
        matches!(self, Role::TableInterior | Role::TableLeaf | Role::IndexInterior | Role::IndexLeaf)
    }
}

/// Space used by one table or index.
#[derive(Debug, Clone, Default)]
pub struct ObjectStats {
    pub name: String,
    pub typ: String,
    pub tbl: String,
    pub root: u32,
    pub pages: u64,
    pub interior: u64,
    pub leaf: u64,
    pub overflow: u64,
    pub cells: u64,
    pub entries: u64,
    pub depth: u64,
    pub payload: i64,
    pub overhead: i64,
    pub unused: i64,
    pub fragmented: i64,
    pub bytes: u64,
    pub max_payload: u64,
    pub without_rowid: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FreeStats {
    pub pages: u64,
    pub trunk: u64,
    pub leaf: u64,
}

/// Owner of a page.
pub const NO_OWNER: i32 = -1;
pub const FREELIST: i32 = -2;

#[derive(Debug, Clone)]
pub struct PageMap {
    /// Index into `objects`, or NO_OWNER / FREELIST. Indexed by page number (entry 0 unused).
    pub owner: Vec<i32>,
    pub role: Vec<Option<Role>>,
    pub objects: Vec<ObjectStats>,
    pub free: FreeStats,
    pub ptrmap: u64,
    pub orphans: u64,
    pub lock: u64,
    pub problems: Vec<String>,
}

impl PageMap {
    pub fn role_name(&self, n: u32) -> &'static str {
        self.role.get(n as usize).copied().flatten().map(|r| r.name()).unwrap_or("")
    }
    pub fn owner_name(&self, n: u32) -> Option<&str> {
        match self.owner.get(n as usize).copied().unwrap_or(NO_OWNER) {
            FREELIST => Some("(freelist)"),
            k if k >= 0 => Some(&self.objects[k as usize].name),
            _ => None,
        }
    }
}

pub(crate) fn build(db: &Db) -> PageMap {
    let pg = db.pages();
    let h = &db.header;
    let count = h.page_count as usize;
    let mut owner = vec![NO_OWNER; count + 1];
    let mut role: Vec<Option<Role>> = vec![None; count + 1];
    let mut objects = Vec::new();
    let mut problems = Vec::new();
    let usable = h.usable;

    // Freelist: a chain of trunk pages, each listing leaf pages.
    let mut free = FreeStats::default();
    let mut t = h.freelist_trunk;
    let mut guard = 0;
    while t != 0 {
        guard += 1;
        if guard > count {
            problems.push("freelist trunk chain loops".to_string());
            break;
        }
        let p = match pg.page(t) {
            Ok(p) => p,
            Err(e) => {
                problems.push(format!("freelist: {e}"));
                break;
            }
        };
        owner[t as usize] = FREELIST;
        role[t as usize] = Some(Role::FreelistTrunk);
        free.trunk += 1;
        let k = be32(p, 4).unwrap_or(0) as usize;
        let mut i = 0;
        while i < k && 8 + 4 * i + 4 <= usable {
            let leaf = be32(p, 8 + 4 * i).unwrap_or(0) as usize;
            if leaf >= 1 && leaf <= count {
                owner[leaf] = FREELIST;
                role[leaf] = Some(Role::FreelistLeaf);
                free.leaf += 1;
            }
            i += 1;
        }
        t = be32(p, 0).unwrap_or(0);
    }
    free.pages = free.trunk + free.leaf;

    // B-trees: sqlite_schema, then every table and index in the schema.
    let mut roots: Vec<(String, String, String, u32, bool)> = vec![("sqlite_schema".into(), "table".into(), "sqlite_schema".into(), 1, false)];
    for o in &db.schema {
        if o.rootpage > 0 {
            roots.push((o.name.clone(), o.typ.clone(), o.tbl_name.clone(), o.rootpage, o.without_rowid()));
        }
    }
    for (name, typ, tbl, root, wr) in roots {
        let idx = objects.len() as i32;
        let mut s = ObjectStats { name, typ, tbl, root, without_rowid: wr, ..Default::default() };
        let mut local_problems = Vec::new();
        let res = pg.walk(root, &mut |bh: &BtreeHeader, cell: Option<&Cell>, depth: usize| match cell {
            None => {
                let n = bh.page as usize;
                if owner[n] != NO_OWNER && owner[n] != idx {
                    let other = if owner[n] == FREELIST { "the freelist".to_string() } else { objects.get(owner[n] as usize).map(|o: &ObjectStats| o.name.clone()).unwrap_or_default() };
                    local_problems.push(format!("page {} is claimed by both {} and {}", bh.page, other, s.name));
                }
                owner[n] = idx;
                role[n] = Some(Role::of(bh));
                s.pages += 1;
                if bh.leaf {
                    s.leaf += 1
                } else {
                    s.interior += 1
                }
                s.depth = s.depth.max(depth as u64 + 1);
                let (payload, overhead, unused) = account_page(&pg, bh, usable, h.reserved);
                s.payload += payload;
                s.overhead += overhead;
                s.unused += unused;
                s.fragmented += bh.fragmented as i64;
            }
            Some(c) => {
                s.cells += 1;
                if bh.leaf || !bh.table {
                    s.entries += 1;
                }
                s.max_payload = s.max_payload.max(c.payload_size.unwrap_or(0) as u64);
                if c.overflow != 0 {
                    let mut chain = Vec::new();
                    if let Err(e) = pg.payload(bh, c, Some(&mut chain)) {
                        local_problems.push(format!("{}: {e}", s.name));
                    }
                    for &n in &chain {
                        owner[n as usize] = idx;
                        role[n as usize] = Some(Role::Overflow);
                        s.overflow += 1;
                        s.pages += 1;
                    }
                    // On overflow pages, 4 bytes are the next-page pointer; the rest of the used part is payload.
                    let on_overflow = (c.payload_size.unwrap_or(0) - c.local) as i64;
                    let n = chain.len() as i64;
                    s.payload += on_overflow;
                    s.overhead += 4 * n;
                    s.unused += n * (usable as i64 - 4) - on_overflow + n * h.reserved as i64;
                }
            }
        });
        if let Err(e) = res {
            local_problems.push(format!("{}: {e}", s.name));
        }
        problems.extend(local_problems);
        s.bytes = s.pages * h.page_size as u64;
        objects.push(s);
    }

    let ptrmap_page = |n: usize| h.auto_vacuum && n >= 2 && (n - 2) % (usable / 5 + 1) == 0;
    let lock_page = 1_073_741_824 / h.page_size + 1;
    let (mut ptrmap, mut orphans, mut lock) = (0, 0, 0);
    for n in 1..=count {
        if owner[n] != NO_OWNER {
            continue;
        }
        if ptrmap_page(n) {
            role[n] = Some(Role::PointerMap);
            ptrmap += 1;
        } else if n == lock_page {
            role[n] = Some(Role::LockByte);
            lock += 1;
        } else {
            role[n] = Some(Role::Unreferenced);
            orphans += 1;
        }
    }
    PageMap { owner, role, objects, free, ptrmap, orphans, lock, problems }
}

/// Where the bytes of one b-tree page go: (payload, overhead, unused).
pub(crate) fn account_page(pg: &crate::Pages, h: &BtreeHeader, usable: usize, reserved: usize) -> (i64, i64, i64) {
    let header = h.pointers_end() as i64;
    let (mut payload, mut overhead) = (0i64, 0i64);
    for &ptr in &h.pointers {
        if let Ok(c) = pg.cell(h, ptr) {
            payload += c.local as i64;
            overhead += (c.size - c.local) as i64;
        }
    }
    let unused = usable as i64 - header - payload - overhead;
    (payload, header + overhead + reserved as i64, unused.max(0))
}

#[derive(Debug, Clone)]
pub struct CellInfo {
    pub index: usize,
    pub cell: Cell,
    pub record: Option<RecordInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Region {
    pub from: usize,
    pub to: usize,
    pub kind: &'static str,
    pub label: String,
    /// Index into `Layout::cells` for cell regions.
    pub cell: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub page: u32,
    pub role: &'static str,
    pub owner: Option<String>,
    pub btree: Option<BtreeHeader>,
    pub cells: Vec<CellInfo>,
    pub regions: Vec<Region>,
}

pub(crate) fn layout(db: &Db, n: u32) -> Result<Layout> {
    let map = db.page_map();
    let pg = db.pages();
    let p = pg.page(n)?;
    let (page_size, usable) = (db.header.page_size, db.header.usable);
    let role = map.role.get(n as usize).copied().flatten();
    let mut regions: Vec<Region> = Vec::new();
    let r = |regions: &mut Vec<Region>, from: usize, to: usize, kind: &'static str, label: String, cell: Option<usize>| {
        if to > from {
            regions.push(Region { from, to: to.min(page_size), kind, label, cell });
        }
    };
    if n == 1 {
        r(&mut regions, 0, 100, "fileheader", "database file header".into(), None);
    }
    let owner = map.owner_name(n).map(|s| s.to_string());
    let role_name = role.map(|r| r.name()).unwrap_or("page");
    if let (Some(rl), Ok(Some(h))) = (role, pg.btree_header(n)) {
        if rl.is_btree() {
            r(&mut regions, h.offset, h.offset + h.header_size, "header", format!("{} page header", h.kind()), None);
            r(&mut regions, h.offset + h.header_size, h.pointers_end(), "pointers", format!("cell pointer array ({})", h.cells), None);
            r(&mut regions, h.pointers_end(), h.content_start.min(usable), "unallocated", "unallocated space".into(), None);
            let mut cells = Vec::new();
            for (i, &ptr) in h.pointers.iter().enumerate() {
                match pg.cell(&h, ptr) {
                    Ok(c) => {
                        let mut info = CellInfo { index: i, cell: c.clone(), record: None, error: None };
                        if c.payload_size.is_some() {
                            match pg.payload(&h, &c, None).and_then(|pl| pg.record_info(&pl)) {
                                Ok(rec) => info.record = Some(rec),
                                Err(e) => info.error = Some(e.0),
                            }
                        }
                        r(&mut regions, ptr, ptr + c.size, "cell", format!("cell {i}"), Some(cells.len()));
                        cells.push(info);
                    }
                    Err(e) => r(&mut regions, ptr, ptr + 4, "bad", format!("cell {i}: {e}"), None),
                }
            }
            // Freeblocks: a linked list of [next:2][size:2] inside the content area.
            let mut fb = h.first_freeblock;
            let mut guard = 0;
            while fb != 0 && guard < 10000 && fb + 4 <= page_size {
                guard += 1;
                let size = be16(p, fb + 2).unwrap_or(0);
                r(&mut regions, fb, fb + size, "freeblock", format!("freeblock ({size} bytes)"), None);
                fb = be16(p, fb).unwrap_or(0);
            }
            if db.header.reserved > 0 {
                r(&mut regions, usable, page_size, "reserved", "reserved bytes".into(), None);
            }
            regions.sort_by_key(|x| x.from);
            return Ok(Layout { page: n, role: rl.name(), owner, btree: Some(h), cells, regions });
        }
    }
    match role {
        Some(Role::Overflow) => {
            r(&mut regions, 0, 4, "header", "next overflow page".into(), None);
            r(&mut regions, 4, usable, "payload", "overflow payload".into(), None);
        }
        Some(Role::FreelistTrunk) => {
            let k = (be32(p, 4).unwrap_or(0) as usize).min((usable - 8) / 4);
            r(&mut regions, 0, 4, "header", "next trunk page".into(), None);
            r(&mut regions, 4, 8, "header", "leaf count".into(), None);
            r(&mut regions, 8, 8 + 4 * k, "pointers", format!("{k} free leaf pages"), None);
            r(&mut regions, 8 + 4 * k, usable, "unallocated", "unused".into(), None);
        }
        _ => r(&mut regions, if n == 1 { 100 } else { 0 }, usable, "unallocated", role_name.to_string(), None),
    }
    if n > db.header.page_count {
        return err(format!("Page {n} is outside the file."));
    }
    Ok(Layout { page: n, role: role_name, owner, btree: None, cells: Vec::new(), regions })
}
