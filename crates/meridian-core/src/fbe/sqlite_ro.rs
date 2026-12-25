//! Zero-C-dependency read-only SQLite3 + WAL parser tailored for Android FBEv2 databases:
//! - `/data/system/locksettings.db` (`locksettings` table)
//! - `/data/misc/keystore/persistent.sqlite` (`keyentry` & `blobentry` tables)
//!
//! Strictly read-only: never creates or modifies `-wal` / `-shm` / journal files on `/data`.

use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::fbe::CredentialType;

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const WAL_MAGIC_LE: u32 = 0x377f_0682;
const WAL_MAGIC_BE: u32 = 0x377f_0683;

/// Decoded SQLite record column value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Float(f64),
    Blob(Vec<u8>),
    Text(String),
}

impl SqlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Text(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

/// Extracted Android user lock screen metadata from `/data/system/locksettings.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockSettingsInfo {
    pub user_id: u32,
    pub sp_handle: Option<u64>,
    pub password_quality: i64,
    pub pattern_grid_size: u8,
    pub pin_length: Option<u8>,
    pub credential_type: CredentialType,
}

/// Extracted Keystore 2.0 KeyMint keyblob from `/data/misc/keystore/persistent.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keystore2Blob {
    pub keyentry_id: i64,
    pub alias: String,
    pub domain: i64,
    pub namespace: i64,
    pub subcomponent_type: i64,
    pub blob: Vec<u8>,
    pub iv: Option<Vec<u8>>,
    pub tag: Option<Vec<u8>>,
    pub metadata_encrypted: bool,
}

/// Read-only in-memory SQLite3 database with optional committed WAL overlay.
pub struct SqliteRoDb {
    raw: Vec<u8>,
    page_size: usize,
    usable_size: usize,
    wal_pages: HashMap<u32, Vec<u8>>,
}

impl SqliteRoDb {
    /// Open a SQLite3 database file (and automatically overlay its sibling `-wal` if present).
    pub fn open(path: &Path) -> Result<Self> {
        let raw = fs::read(path).with_context(|| format!("读取 SQLite 文件失败: {}", path.display()))?;
        let wal_path = Path::new(&format!("{}-wal", path.display())).to_path_buf();
        let wal_raw = if wal_path.is_file() {
            fs::read(&wal_path).ok()
        } else {
            None
        };
        Self::from_bytes(raw, wal_raw.as_deref())
    }

    /// Construct from raw database bytes and optional raw `-wal` bytes (ideal for unit tests).
    pub fn from_bytes(raw: Vec<u8>, wal_raw: Option<&[u8]>) -> Result<Self> {
        ensure!(raw.len() >= 100, "SQLite 文件过短 (<100 字节)");
        ensure!(&raw[..16] == SQLITE_HEADER_MAGIC, "无效的 SQLite3 文件头");
        let ps_raw = u16::from_be_bytes([raw[16], raw[17]]) as usize;
        let page_size = if ps_raw == 1 { 65536 } else { ps_raw };
        ensure!(
            page_size >= 512 && page_size.is_power_of_two(),
            "非法 SQLite 页大小: {page_size}"
        );
        let reserved = raw[20] as usize;
        ensure!(reserved < page_size, "非法 SQLite 保留页字节数: {reserved}");
        let usable_size = page_size - reserved;

        let mut db = Self {
            raw,
            page_size,
            usable_size,
            wal_pages: HashMap::new(),
        };
        if let Some(wal) = wal_raw {
            db.apply_wal(wal);
        }
        Ok(db)
    }

    fn apply_wal(&mut self, wal: &[u8]) {
        if wal.len() < 32 {
            return;
        }
        let magic = u32::from_be_bytes([wal[0], wal[1], wal[2], wal[3]]);
        let big_endian_cksum = match magic {
            WAL_MAGIC_LE => false,
            WAL_MAGIC_BE => true,
            _ => return,
        };
        let wal_ps = u32::from_be_bytes([wal[8], wal[9], wal[10], wal[11]]) as usize;
        if wal_ps != self.page_size {
            return;
        }
        let hdr_salt1 = u32::from_be_bytes([wal[16], wal[17], wal[18], wal[19]]);
        let hdr_salt2 = u32::from_be_bytes([wal[20], wal[21], wal[22], wal[23]]);
        let (mut s0, mut s1) = wal_checksum(&wal[..24], 0, 0, big_endian_cksum);
        let exp0 = u32::from_be_bytes([wal[24], wal[25], wal[26], wal[27]]);
        let exp1 = u32::from_be_bytes([wal[28], wal[29], wal[30], wal[31]]);
        if s0 != exp0 || s1 != exp1 {
            return;
        }

        let frame_size = 24 + self.page_size;
        let mut pos = 32usize;
        let mut pending: Vec<(u32, Vec<u8>)> = Vec::new();
        while pos + frame_size <= wal.len() {
            let fhdr = &wal[pos..pos + 24];
            let pgno = u32::from_be_bytes([fhdr[0], fhdr[1], fhdr[2], fhdr[3]]);
            let db_size_after_commit = u32::from_be_bytes([fhdr[4], fhdr[5], fhdr[6], fhdr[7]]);
            let salt1 = u32::from_be_bytes([fhdr[8], fhdr[9], fhdr[10], fhdr[11]]);
            let salt2 = u32::from_be_bytes([fhdr[12], fhdr[13], fhdr[14], fhdr[15]]);
            if salt1 != hdr_salt1 || salt2 != hdr_salt2 || pgno == 0 {
                break;
            }
            let page_data = &wal[pos + 24..pos + frame_size];
            let (ns0, ns1) = wal_checksum(&fhdr[..8], s0, s1, big_endian_cksum);
            let (ns0, ns1) = wal_checksum(page_data, ns0, ns1, big_endian_cksum);
            let fck0 = u32::from_be_bytes([fhdr[16], fhdr[17], fhdr[18], fhdr[19]]);
            let fck1 = u32::from_be_bytes([fhdr[20], fhdr[21], fhdr[22], fhdr[23]]);
            if ns0 != fck0 || ns1 != fck1 {
                break;
            }
            s0 = ns0;
            s1 = ns1;
            pending.push((pgno, page_data.to_vec()));
            if db_size_after_commit > 0 {
                for (p, data) in pending.drain(..) {
                    self.wal_pages.insert(p, data);
                }
            }
            pos += frame_size;
        }
    }

    fn page(&self, pgno: u32) -> Result<&[u8]> {
        ensure!(pgno >= 1, "SQLite 页号从 1 开始");
        if let Some(p) = self.wal_pages.get(&pgno) {
            return Ok(p.as_slice());
        }
        let start = (pgno as usize - 1) * self.page_size;
        let end = start + self.page_size;
        ensure!(end <= self.raw.len(), "SQLite 页 {pgno} 超出文件范围");
        Ok(&self.raw[start..end])
    }

    /// Read all `(rowid, columns)` rows from a table B-tree rooted at `root_page`.
    pub fn scan_table_btree(&self, root_page: u32) -> Result<Vec<(i64, Vec<SqlValue>)>> {
        let mut out = Vec::new();
        self.visit_table_page(root_page, 0, &mut out)?;
        Ok(out)
    }

    fn visit_table_page(
        &self,
        pgno: u32,
        depth: usize,
        out: &mut Vec<(i64, Vec<SqlValue>)>,
    ) -> Result<()> {
        ensure!(depth < 64, "SQLite B-tree 深度超限");
        let page = self.page(pgno)?;
        let hdr_off = if pgno == 1 { 100 } else { 0 };
        ensure!(hdr_off + 8 <= page.len(), "SQLite 页头截断");
        let page_type = page[hdr_off];
        let cell_count = u16::from_be_bytes([page[hdr_off + 3], page[hdr_off + 4]]) as usize;

        match page_type {
            0x05 => {
                // Interior table B-tree page
                ensure!(hdr_off + 12 <= page.len(), "SQLite interior 页头截断");
                let right_child = u32::from_be_bytes([
                    page[hdr_off + 8],
                    page[hdr_off + 9],
                    page[hdr_off + 10],
                    page[hdr_off + 11],
                ]);
                let ptrs_off = hdr_off + 12;
                for i in 0..cell_count {
                    let po = ptrs_off + i * 2;
                    if po + 2 > page.len() {
                        break;
                    }
                    let cell_off = u16::from_be_bytes([page[po], page[po + 1]]) as usize;
                    if cell_off + 4 > page.len() {
                        continue;
                    }
                    let child = u32::from_be_bytes([
                        page[cell_off],
                        page[cell_off + 1],
                        page[cell_off + 2],
                        page[cell_off + 3],
                    ]);
                    self.visit_table_page(child, depth + 1, out)?;
                }
                if right_child >= 1 {
                    self.visit_table_page(right_child, depth + 1, out)?;
                }
            }
            0x0D => {
                // Leaf table B-tree page
                let ptrs_off = hdr_off + 8;
                let max_local = self.usable_size.saturating_sub(35);
                let min_local = ((self.usable_size.saturating_sub(12)) * 32 / 255).saturating_sub(23);

                for i in 0..cell_count {
                    let po = ptrs_off + i * 2;
                    if po + 2 > page.len() {
                        break;
                    }
                    let mut c = u16::from_be_bytes([page[po], page[po + 1]]) as usize;
                    let (payload_len_u64, n1) = read_varint(&page[c..])?;
                    c += n1;
                    let (rowid_u64, n2) = read_varint(&page[c..])?;
                    c += n2;
                    let payload_len = payload_len_u64 as usize;
                    let rowid = rowid_u64 as i64;

                    let payload = if payload_len <= max_local {
                        ensure!(c + payload_len <= page.len(), "SQLite leaf payload 越界");
                        page[c..c + payload_len].to_vec()
                    } else {
                        let k = min_local
                            + ((payload_len - min_local) % self.usable_size.saturating_sub(4).max(1));
                        let inline_len = if k <= max_local { k } else { min_local };
                        ensure!(c + inline_len + 4 <= page.len(), "SQLite overflow 指针越界");
                        let mut buf = Vec::with_capacity(payload_len);
                        buf.extend_from_slice(&page[c..c + inline_len]);
                        let mut ovf = u32::from_be_bytes([
                            page[c + inline_len],
                            page[c + inline_len + 1],
                            page[c + inline_len + 2],
                            page[c + inline_len + 3],
                        ]);
                        let mut hops = 0usize;
                        while buf.len() < payload_len && ovf != 0 && hops < 4096 {
                            let op = self.page(ovf)?;
                            ovf = u32::from_be_bytes([op[0], op[1], op[2], op[3]]);
                            let take = (payload_len - buf.len()).min(self.usable_size.saturating_sub(4));
                            buf.extend_from_slice(&op[4..4 + take]);
                            hops += 1;
                        }
                        buf
                    };

                    if let Ok(cols) = decode_record(&payload) {
                        out.push((rowid, cols));
                    }
                }
            }
            other => bail!("不支持的 SQLite 表页类型: 0x{other:02x} (pgno={pgno})"),
        }
        Ok(())
    }

    /// Find a table's `(root_page, column_names)` from `sqlite_master` (page 1).
    pub fn table_schema(&self, table_name: &str) -> Result<(u32, Vec<(String, bool)>)> {
        let master = self.scan_table_btree(1)?;
        for (_rowid, cols) in master {
            let kind = cols.first().and_then(SqlValue::as_str).unwrap_or("");
            let name = cols.get(1).and_then(SqlValue::as_str).unwrap_or("");
            if kind == "table" && name.eq_ignore_ascii_case(table_name) {
                let root = cols.get(3).and_then(SqlValue::as_i64).unwrap_or(0) as u32;
                let ddl = cols.get(4).and_then(SqlValue::as_str).unwrap_or("");
                let columns = parse_create_table_columns(ddl);
                ensure!(root >= 1, "表 {table_name} rootpage 无效");
                return Ok((root, columns));
            }
        }
        bail!("SQLite 数据库中未找到表: {table_name}");
    }

    /// Read all rows of `table_name` as maps of `lowercase_col_name -> SqlValue`.
    /// Automatically substitutes SQLite `INTEGER PRIMARY KEY` NULL slots with the rowid.
    pub fn query_table_maps(&self, table_name: &str) -> Result<Vec<HashMap<String, SqlValue>>> {
        let (root, columns) = self.table_schema(table_name)?;
        let rows = self.scan_table_btree(root)?;
        let mut out = Vec::with_capacity(rows.len());
        for (rowid, vals) in rows {
            let mut map = HashMap::with_capacity(columns.len());
            for (idx, (col_name, is_int_pk)) in columns.iter().enumerate() {
                let val = match vals.get(idx) {
                    Some(SqlValue::Null) | None if *is_int_pk => SqlValue::Int(rowid),
                    Some(v) => v.clone(),
                    None => SqlValue::Null,
                };
                map.insert(col_name.clone(), val);
            }
            out.push(map);
        }
        Ok(out)
    }
}

/// Extract Android lockscreen metadata for `user_id` from `locksettings.db` (read-only).
pub fn read_locksettings_db(path: &Path, user_id: u32) -> Result<LockSettingsInfo> {
    let db = SqliteRoDb::open(path)?;
    read_locksettings_from_db(&db, user_id)
}

pub fn read_locksettings_from_db(db: &SqliteRoDb, user_id: u32) -> Result<LockSettingsInfo> {
    let rows = db.query_table_maps("locksettings")?;
    let mut sp_handle: Option<u64> = None;
    let mut password_quality: i64 = 0;
    let mut pattern_grid_size: u8 = 3;
    let mut pin_length: Option<u8> = None;

    for row in rows {
        let uid = row.get("user").and_then(SqlValue::as_i64).unwrap_or(-1);
        if uid != user_id as i64 {
            continue;
        }
        let Some(name) = row.get("name").and_then(SqlValue::as_str) else {
            continue;
        };
        let val = row.get("value");
        match name {
            "sp-handle" => {
                if let Some(v) = val.and_then(SqlValue::as_i64) {
                    sp_handle = Some(v as u64);
                }
            }
            "lockscreen.password_type" => {
                if let Some(v) = val.and_then(SqlValue::as_i64) {
                    password_quality = v;
                }
            }
            "lock_pattern_size" => {
                if let Some(v) = val.and_then(SqlValue::as_i64) {
                    pattern_grid_size = (v as u8).clamp(3, 6);
                }
            }
            "lockscreen.pin_length" => {
                if let Some(v) = val.and_then(SqlValue::as_i64) {
                    if (4..=16).contains(&v) {
                        pin_length = Some(v as u8);
                    }
                }
            }
            _ => {}
        }
    }

    let credential_type =
        CredentialType::from_android_quality(password_quality, pattern_grid_size, pin_length);
    Ok(LockSettingsInfo {
        user_id,
        sp_handle,
        password_quality,
        pattern_grid_size,
        pin_length,
        credential_type,
    })
}

/// Extract a Keystore 2.0 KeyMint keyblob (e.g. `alias = "synthetic_password_<hex>"`)
/// from `/data/misc/keystore/persistent.sqlite` strictly read-only.
pub fn read_keystore2_blob(path: &Path, alias: &str) -> Result<Option<Keystore2Blob>> {
    let db = SqliteRoDb::open(path)?;
    read_keystore2_blob_from_db(&db, alias)
}

pub fn read_keystore2_blob_from_db(db: &SqliteRoDb, alias: &str) -> Result<Option<Keystore2Blob>> {
    let entries = db.query_table_maps("keyentry")?;
    let mut target_entry: Option<(i64, i64, i64)> = None;
    for row in entries {
        let row_alias = row.get("alias").and_then(SqlValue::as_str).unwrap_or("");
        if row_alias == alias {
            let id = row.get("id").and_then(SqlValue::as_i64).unwrap_or(-1);
            let domain = row.get("domain").and_then(SqlValue::as_i64).unwrap_or(0);
            let ns = row.get("namespace").and_then(SqlValue::as_i64).unwrap_or(0);
            if id >= 0 {
                target_entry = Some((id, domain, ns));
                break;
            }
        }
    }
    let Some((keyentry_id, domain, namespace)) = target_entry else {
        return Ok(None);
    };

    let blobs = db.query_table_maps("blobentry")?;
    // Keystore 2.0 subcomponent_type: 1 = KEY_BLOB
    let mut best: Option<Keystore2Blob> = None;
    for row in blobs {
        let kid = row.get("keyentryid").and_then(SqlValue::as_i64).unwrap_or(-1);
        if kid != keyentry_id {
            continue;
        }
        let sub = row
            .get("subcomponent_type")
            .and_then(SqlValue::as_i64)
            .unwrap_or(1);
        let Some(blob) = row.get("blob").and_then(SqlValue::as_blob) else {
            continue;
        };
        let iv = row.get("iv").and_then(SqlValue::as_blob).map(|b| b.to_vec());
        let tag = row.get("tag").and_then(SqlValue::as_blob).map(|b| b.to_vec());
        let metadata_encrypted = iv.as_ref().is_some_and(|v| !v.is_empty());
        let candidate = Keystore2Blob {
            keyentry_id,
            alias: alias.to_string(),
            domain,
            namespace,
            subcomponent_type: sub,
            blob: blob.to_vec(),
            iv,
            tag,
            metadata_encrypted,
        };
        if sub == 1 {
            return Ok(Some(candidate));
        }
        if best.is_none() {
            best = Some(candidate);
        }
    }
    Ok(best)
}

fn wal_checksum(data: &[u8], mut s0: u32, mut s1: u32, big_endian: bool) -> (u32, u32) {
    let mut i = 0usize;
    while i + 8 <= data.len() {
        let x0 = if big_endian {
            u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]])
        } else {
            u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]])
        };
        let x1 = if big_endian {
            u32::from_be_bytes([data[i + 4], data[i + 5], data[i + 6], data[i + 7]])
        } else {
            u32::from_le_bytes([data[i + 4], data[i + 5], data[i + 6], data[i + 7]])
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
        i += 8;
    }
    (s0, s1)
}

fn read_varint(buf: &[u8]) -> Result<(u64, usize)> {
    let mut val = 0u64;
    for (i, &b) in buf.iter().take(9).enumerate() {
        if i == 8 {
            val = (val << 8) | (b as u64);
            return Ok((val, 9));
        }
        val = (val << 7) | ((b & 0x7F) as u64);
        if (b & 0x80) == 0 {
            return Ok((val, i + 1));
        }
    }
    bail!("SQLite varint 截断")
}

fn read_signed_be(buf: &[u8]) -> i64 {
    let sign = if buf.first().copied().unwrap_or(0) & 0x80 != 0 {
        -1i64
    } else {
        0i64
    };
    let mut v = sign;
    for &b in buf {
        v = (v << 8) | (b as i64);
    }
    v
}

fn decode_record(payload: &[u8]) -> Result<Vec<SqlValue>> {
    let (hdr_len_u64, n) = read_varint(payload)?;
    let hdr_len = hdr_len_u64 as usize;
    ensure!(hdr_len >= n && hdr_len <= payload.len(), "SQLite record 头长度无效");
    let mut serial_types = Vec::new();
    let mut pos = n;
    while pos < hdr_len {
        let (st, m) = read_varint(&payload[pos..hdr_len])?;
        serial_types.push(st);
        pos += m;
    }

    let mut body_pos = hdr_len;
    let mut cols = Vec::with_capacity(serial_types.len());
    for st in serial_types {
        match st {
            0 => cols.push(SqlValue::Null),
            1 => {
                ensure!(body_pos + 1 <= payload.len(), "record i8 越界");
                cols.push(SqlValue::Int(payload[body_pos] as i8 as i64));
                body_pos += 1;
            }
            2 => {
                ensure!(body_pos + 2 <= payload.len(), "record i16 越界");
                cols.push(SqlValue::Int(read_signed_be(&payload[body_pos..body_pos + 2])));
                body_pos += 2;
            }
            3 => {
                ensure!(body_pos + 3 <= payload.len(), "record i24 越界");
                cols.push(SqlValue::Int(read_signed_be(&payload[body_pos..body_pos + 3])));
                body_pos += 3;
            }
            4 => {
                ensure!(body_pos + 4 <= payload.len(), "record i32 越界");
                cols.push(SqlValue::Int(read_signed_be(&payload[body_pos..body_pos + 4])));
                body_pos += 4;
            }
            5 => {
                ensure!(body_pos + 6 <= payload.len(), "record i48 越界");
                cols.push(SqlValue::Int(read_signed_be(&payload[body_pos..body_pos + 6])));
                body_pos += 6;
            }
            6 => {
                ensure!(body_pos + 8 <= payload.len(), "record i64 越界");
                cols.push(SqlValue::Int(read_signed_be(&payload[body_pos..body_pos + 8])));
                body_pos += 8;
            }
            7 => {
                ensure!(body_pos + 8 <= payload.len(), "record f64 越界");
                let bits = u64::from_be_bytes(payload[body_pos..body_pos + 8].try_into().unwrap());
                cols.push(SqlValue::Float(f64::from_bits(bits)));
                body_pos += 8;
            }
            8 => cols.push(SqlValue::Int(0)),
            9 => cols.push(SqlValue::Int(1)),
            t if t >= 12 && t % 2 == 0 => {
                let len = ((t - 12) / 2) as usize;
                ensure!(body_pos + len <= payload.len(), "record blob 越界");
                cols.push(SqlValue::Blob(payload[body_pos..body_pos + len].to_vec()));
                body_pos += len;
            }
            t if t >= 13 && t % 2 == 1 => {
                let len = ((t - 13) / 2) as usize;
                ensure!(body_pos + len <= payload.len(), "record text 越界");
                let s = String::from_utf8_lossy(&payload[body_pos..body_pos + len]).into_owned();
                cols.push(SqlValue::Text(s));
                body_pos += len;
            }
            _ => cols.push(SqlValue::Null),
        }
    }
    Ok(cols)
}

/// Extract `(lowercase_column_name, is_integer_primary_key)` from a `CREATE TABLE ... (...)` DDL.
fn parse_create_table_columns(ddl: &str) -> Vec<(String, bool)> {
    let Some(open) = ddl.find('(') else {
        return Vec::new();
    };
    let Some(close) = ddl.rfind(')') else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    let body = &ddl[open + 1..close];
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for ch in body.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }

    let mut cols = Vec::new();
    for p in parts {
        let trimmed = p.trim();
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("PRIMARY KEY")
            || upper.starts_with("UNIQUE")
            || upper.starts_with("FOREIGN KEY")
            || upper.starts_with("CHECK")
            || upper.starts_with("CONSTRAINT")
        {
            continue;
        }
        let first_tok = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']');
        if !first_tok.is_empty() {
            let is_int_pk = upper.contains("INTEGER") && upper.contains("PRIMARY KEY");
            cols.push((first_tok.to_ascii_lowercase(), is_int_pk));
        }
    }
    cols
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn parse_real_sqlite3_and_wal_locksettings_and_keystore2() -> Result<()> {
        // Generate authentic SQLite3 + WAL databases via python3's built-in sqlite3 module
        // when available on the host, verifying bit-exact compatibility with Android DBs.
        let dir = std::env::temp_dir().join(format!("meridian-sqlite-ro-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        let ls_path = dir.join("locksettings.db");
        let ks_path = dir.join("persistent.sqlite");
        let py_script = r#"
import sqlite3, sys
ls_path, ks_path = sys.argv[1], sys.argv[2]

c = sqlite3.connect(ls_path)
c.execute("PRAGMA journal_mode=WAL")
c.execute("CREATE TABLE locksettings (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, user INTEGER, value TEXT)")
c.execute("INSERT INTO locksettings (name, user, value) VALUES ('sp-handle', 0, '1234567890123456')")
c.execute("INSERT INTO locksettings (name, user, value) VALUES ('lockscreen.password_type', 0, '131072')")
c.execute("INSERT INTO locksettings (name, user, value) VALUES ('lockscreen.pin_length', 0, '6')")
c.commit()
# Keep a committed WAL update uncheckpointed so WAL overlay is exercised!
c.execute("UPDATE locksettings SET value = '65536' WHERE name = 'lockscreen.password_type'")
c.execute("INSERT INTO locksettings (name, user, value) VALUES ('lock_pattern_size', 0, '4')")
c.commit()

k = sqlite3.connect(ks_path)
k.execute("CREATE TABLE keyentry (id INTEGER UNIQUE, creation_date INTEGER, domain INTEGER, namespace INTEGER, alias TEXT, state INTEGER, km_uuid BLOB)")
k.execute("CREATE TABLE blobentry (id INTEGER PRIMARY KEY, subcomponent_type INTEGER, keyentryid INTEGER, blob BLOB, iv BLOB, tag BLOB)")
big_blob = bytes([0xAB] * 5000) # forces SQLite overflow pages!
k.execute("INSERT INTO keyentry VALUES (42, 1700000000, 2, 1000, 'synthetic_password_000462d53c8abac0', 2, X'1122')")
k.execute("INSERT INTO blobentry (subcomponent_type, keyentryid, blob, iv, tag) VALUES (1, 42, ?, NULL, NULL)", (big_blob,))
k.commit()
k.close()
# Close locksettings cleanly only after reading? Copy WAL before close!
import shutil, os
if os.path.exists(ls_path + "-wal"):
    shutil.copyfile(ls_path, ls_path + ".snap")
    shutil.copyfile(ls_path + "-wal", ls_path + ".snap-wal")
c.close()
"#;
        let ok = Command::new("python3")
            .args(["-c", py_script, ls_path.to_str().unwrap(), ks_path.to_str().unwrap()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if ok {
            let snap_path = dir.join("locksettings.db.snap");
            let test_ls = if snap_path.is_file() { &snap_path } else { &ls_path };
            let info = read_locksettings_db(test_ls, 0)?;
            assert_eq!(info.sp_handle, Some(1234567890123456));
            assert_eq!(info.password_quality, 65536);
            assert_eq!(info.pattern_grid_size, 4);
            assert_eq!(info.credential_type, CredentialType::Pattern { grid_size: 4 });

            let ks = read_keystore2_blob(&ks_path, "synthetic_password_000462d53c8abac0")?
                .expect("keyblob must be found");
            assert_eq!(ks.keyentry_id, 42);
            assert_eq!(ks.blob.len(), 5000);
            assert!(ks.blob.iter().all(|&b| b == 0xAB));
            assert!(!ks.metadata_encrypted);
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
