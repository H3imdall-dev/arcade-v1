//! Storage layer for Arcade V1.0: one libmdbx file per database
//! (`chain.mdbx`, `arcade.mdbx`), each with a fixed, declared set of tables.
//!
//! Rules this crate enforces:
//! - Every table is declared up front in a [`Schema`]; there is no ad-hoc table creation.
//! - Table names carry a version (`core.v1.txs`). Tables are never altered in place.
//! - A database records its schema name and version in `_meta`. Opening a file with
//!   a different schema name is refused; an older version runs the schema's ordered
//!   migrations, each in one write transaction; a newer version is refused.
//! - All writes go through [`Store::write`], one transaction, committed or not at all.

pub mod flatten;
pub mod key;
mod stream;
pub mod vlog;

pub use stream::Streaming;
pub use vlog::VLog;

use libmdbx::{
    Database, DatabaseOptions, Mode, NoWriteMap, ReadWriteOptions, SyncMode, TableFlags,
    Transaction, WriteFlags, RO, RW,
};
use std::path::{Path, PathBuf};

pub use key::KeyBuf;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("mdbx: {0}")]
    Mdbx(#[from] libmdbx::Error),
    #[error("table `{0}` is not declared in the schema")]
    UnknownTable(String),
    #[error("database is schema `{found}`, expected `{expected}`")]
    WrongSchema { expected: String, found: String },
    #[error("database schema version {found} is newer than this program ({supported})")]
    TooNew { found: u32, supported: u32 },
    #[error("missing migration to version {0}")]
    MissingMigration(u32),
    #[error("corrupt value in `{table}`: {why}")]
    Corrupt { table: &'static str, why: &'static str },
    #[error("{0}")]
    Other(String),
    /// A block that breaks its chain's rules (as opposed to a damaged copy or a local fault):
    /// the caller should never try to connect it again. `block` is its id.
    #[error("invalid block: {why}")]
    InvalidBlock { block: [u8; 32], why: String },
}

pub type Result<T> = std::result::Result<T, StoreError>;

const META: &str = "_meta";
const META_SCHEMA: &[u8] = b"schema";
const META_VERSION: &[u8] = b"version";

#[derive(Clone, Copy, Debug)]
pub struct TableDef {
    pub name: &'static str,
    /// Several sorted values per key (libmdbx DUP_SORT).
    pub dup: bool,
}

impl TableDef {
    pub const fn plain(name: &'static str) -> Self {
        TableDef { name, dup: false }
    }
    pub const fn dup(name: &'static str) -> Self {
        TableDef { name, dup: true }
    }
}

/// A migration from `to - 1` to `to`, run inside one write transaction.
pub struct Migration {
    pub to: u32,
    pub run: fn(&WriteTxn) -> Result<()>,
}

pub struct Schema {
    /// e.g. "chain" or "arcade". A file is only ever opened with its own schema.
    pub name: &'static str,
    pub version: u32,
    pub tables: &'static [TableDef],
    pub migrations: &'static [Migration],
    /// Upper bound the file may grow to.
    pub max_size: isize,
}

/// Room for add-on index tables (ord, tokens, other chains' protocols) created later
/// with [`Store::add_table`]; they must be named under a prefix in `ADDON_PREFIXES`.
pub const ADDON_TABLE_SLOTS: u64 = 256;
pub const ADDON_PREFIXES: &[&str] = &["ord.", "tok.", "names.", "sites.", "maps.", "ledger.", "msg.", "coll.", "dproto.", "dune.", "addon."];

/// Upper bound passed to libmdbx. On Linux this is only a ceiling. On Windows this
/// build of libmdbx reserves the whole bound with one `NtMapViewOfSection`, so a
/// multi-terabyte ceiling (fine on Linux) exhausts the process once a few databases
/// are open. 512 GiB is still room for a large chain; the file grows up to that.
fn geometry_max(requested: isize) -> isize {
    #[cfg(windows)]
    {
        const CAP: isize = 512 << 30;
        if requested > CAP { CAP } else { requested }
    }
    #[cfg(not(windows))]
    {
        requested
    }
}

/// When libmdbx gives free space at the end of the file back (MDBX shrink_threshold; None = its default, twice the
/// growth step). On Windows a shrink remaps the file, and to do that libmdbx suspends every thread that has it mapped
/// (SuspendThread); a suspended thread holding a lock the shrinking one then needs (the allocator's, a reader's) stops
/// both, and the arcade hung. 0 turns shrinking off there: the file keeps its size and reuses its free pages.
fn shrink_threshold() -> Option<isize> {
    if cfg!(windows) {
        Some(0)
    } else {
        None
    }
}

pub struct Store {
    db: Database<NoWriteMap>,
    schema: &'static Schema,
    /// This open database's number in the process (for state kept beside it in memory).
    id: usize,
    /// The file, as the process's memory map lists it (crate::stream).
    path: std::path::PathBuf,
    /// Block bodies kept in flat files beside the file (crate::vlog), when this file uses them.
    vlog: Option<VLog>,
}

impl Drop for Store {
    /// libmdbx flushes a SafeNoSync file when it closes: its bodies go to disk first.
    fn drop(&mut self) {
        if let Some(v) = &self.vlog {
            if let Err(e) = v.sync() {
                eprintln!("{}: syncing its body files on close: {e}", self.path.display());
            }
        }
    }
}

/// libmdbx's page-operation counters (see [`Store::page_ops`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageOps {
    pub newly: u64,
    pub cow: u64,
    pub split: u64,
    pub spill: u64,
    pub unspill: u64,
    pub prefault: u64,
}

impl PageOps {
    /// What happened between `earlier` and these.
    pub fn since(&self, earlier: &PageOps) -> PageOps {
        PageOps {
            newly: self.newly.saturating_sub(earlier.newly),
            cow: self.cow.saturating_sub(earlier.cow),
            split: self.split.saturating_sub(earlier.split),
            spill: self.spill.saturating_sub(earlier.spill),
            unspill: self.unspill.saturating_sub(earlier.unspill),
            prefault: self.prefault.saturating_sub(earlier.prefault),
        }
    }
}

static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
/// How many free page numbers a write may gather from the free list (GC) while looking for
/// a run of contiguous pages for a long value (MDBX_opt_rp_augment_limit). mdbx's default is
/// a third of the file's pages; on a big fragmented file (the 766 GB LTC chain.mdbx, 31M free
/// pages) that search took 30 s for a 1 MB value and 166 s for 2 MB, holding the write lock
/// the whole time, so the ord walk and tip sync stalled. With this cap the same puts take
/// milliseconds; a long value that finds no run in time goes at the end of the file instead
/// (a little growth). 262,144 pages = 1 GiB of 4 KB pages.
const GC_SEARCH_PAGES: u64 = 262_144;

/// Read transactions open at once, at most. libmdbx's default is 61; the index init's read-ahead
/// (32 prefetch threads beside 32 spent-value threads, each holding a read for a whole save) plus
/// the pass and the node's own readers (HTTP, explorer, sync) can pass that, and a reader past
/// the limit gets MDBX_READERS_FULL.
const MAX_READERS: u32 = 256;

fn next_id() -> usize {
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Store {
    /// Open (or create) the single-file database at `path`; every commit is flushed to disk.
    pub fn open(path: impl AsRef<Path>, schema: &'static Schema) -> Result<Store> {
        Self::open_sync(path, schema, true)
    }

    /// Open with a choice of durability. `durable = false` (SafeNoSync) skips the flush on each
    /// commit: safe against the program crashing, while a power cut can lose the last commits.
    /// Right for a database that can be rebuilt (chain.mdbx), never for arcade.mdbx.
    pub fn open_sync(path: impl AsRef<Path>, schema: &'static Schema, durable: bool) -> Result<Store> {
        Self::open_bodies(path, schema, durable, None)
    }

    /// Like [`Store::open_sync`], choosing whether a chain file keeps its block bodies in flat files
    /// (crate::vlog): `None` follows `ARCADE_FLAT_BODIES`, `Some(None)` beside the file, `Some(Some(dir))`
    /// in that folder. A file that already uses body files keeps using them either way.
    pub fn open_bodies(path: impl AsRef<Path>, schema: &'static Schema, durable: bool, bodies: Option<Option<PathBuf>>) -> Result<Store> {
        let db = Database::open_with_options(path.as_ref(), Self::rw_options(schema, durable))?;
        Self::open_db(db, path.as_ref(), schema, durable, bodies)
    }

    /// Read some `_meta` values of a file (no body files set up, no schema change). Opened for writing,
    /// so libmdbx can finish what a stop left (a SafeNoSync file after a kill), which a read-only open
    /// refuses. For tools that must know a file's state before opening it properly (crate::flatten).
    pub fn probe_meta(path: impl AsRef<Path>, schema: &'static Schema, keys: &[&[u8]]) -> Result<Vec<Option<Vec<u8>>>> {
        let db: Database<NoWriteMap> = Database::open_with_options(path.as_ref(), Self::rw_options(schema, false))?;
        let txn = db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        keys.iter().map(|k| Ok(txn.get(&meta, k)?)).collect()
    }

    fn rw_options(schema: &Schema, durable: bool) -> DatabaseOptions {
        DatabaseOptions {
            max_tables: Some(schema.tables.len() as u64 + 1 + ADDON_TABLE_SLOTS),
            max_readers: Some(MAX_READERS),
            no_sub_dir: true,
            rp_augment_limit: Some(GC_SEARCH_PAGES),
            mode: Mode::ReadWrite(ReadWriteOptions {
                sync_mode: if durable { SyncMode::Durable } else { SyncMode::SafeNoSync },
                min_size: None,
                max_size: Some(geometry_max(schema.max_size)),
                growth_step: Some(64 << 20),
                shrink_threshold: shrink_threshold(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn open_db(db: Database<NoWriteMap>, path: &Path, schema: &'static Schema, durable: bool, bodies: Option<Option<PathBuf>>) -> Result<Store> {
        // Split a full page in the middle, not where the new key lands. libmdbx 0.14 defaults to
        // splitting at the insertion point (fewer pages written per commit), which leaves tables
        // written in random key order (address history, spends, coins, the tx index) half-full
        // pages for good: ~135 bytes per 55-byte history row instead of ~100 (tests: 135.6 ->
        // 101.3; txs 64.7 -> 47.3; spends 71.7 -> 53.3). Writes in key order are unchanged (a key
        // that lands at a page's end still splits there). Not stored in the file: pages already
        // written stay as they are, new splits are balanced.
        let rc = unsafe { mdbx_sys::mdbx_env_set_option(db.ptr().0, mdbx_sys::MDBX_opt_prefer_waf_insteadof_balance, 0) };
        if rc != 0 {
            return Err(StoreError::Other(format!("mdbx: setting page splits failed ({rc})")));
        }
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let vlog = vlog_setup(&db, &canon, schema, false, bodies, !durable)?;
        let store = Store { db, schema, id: next_id(), path: canon, vlog };
        store.init()?;
        Ok(store)
    }

    /// Open an existing file for reading only: safe beside the process that writes it (mdbx
    /// readers don't block the writer). No schema change is made; a write fails.
    pub fn open_readonly(path: impl AsRef<Path>, schema: &'static Schema) -> Result<Store> {
        let opts = DatabaseOptions {
            max_tables: Some(schema.tables.len() as u64 + 1 + ADDON_TABLE_SLOTS),
            max_readers: Some(MAX_READERS),
            no_sub_dir: true,
            mode: Mode::ReadOnly,
            ..Default::default()
        };
        let db = Database::open_with_options(path.as_ref(), opts)?;
        let canon = std::fs::canonicalize(path.as_ref()).unwrap_or_else(|_| path.as_ref().to_path_buf());
        let vlog = vlog_setup(&db, &canon, schema, true, None, false)?;
        let store = Store { db, schema, id: next_id(), path: canon, vlog };
        let txn = store.db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        let name: Option<Vec<u8>> = txn.get(&meta, META_SCHEMA)?;
        if name.as_deref() != Some(schema.name.as_bytes()) {
            return Err(StoreError::WrongSchema { expected: schema.name.into(), found: String::from_utf8_lossy(&name.unwrap_or_default()).into() });
        }
        drop(meta);
        drop(txn);
        Ok(store)
    }

    /// This open database's number in the process.
    pub fn id(&self) -> usize {
        self.id
    }

    pub fn schema(&self) -> &'static Schema {
        self.schema
    }

    fn init(&self) -> Result<()> {
        let txn = self.db.begin_rw_txn()?;
        let meta = txn.create_table(Some(META), TableFlags::empty())?;
        let found_name: Option<Vec<u8>> = txn.get(&meta, META_SCHEMA)?;
        let found_ver: Option<[u8; 4]> = txn.get(&meta, META_VERSION)?;
        match found_name {
            None => {
                // Fresh file: create every table at the current version.
                for t in self.schema.tables {
                    txn.create_table(Some(t.name), flags(t))?;
                }
                txn.put(&meta, META_SCHEMA, self.schema.name, WriteFlags::UPSERT)?;
                txn.put(&meta, META_VERSION, self.schema.version.to_be_bytes(), WriteFlags::UPSERT)?;
                txn.commit()?;
                return Ok(());
            }
            Some(n) if n != self.schema.name.as_bytes() => {
                return Err(StoreError::WrongSchema {
                    expected: self.schema.name.into(),
                    found: String::from_utf8_lossy(&n).into(),
                });
            }
            Some(_) => {}
        }
        let mut ver = found_ver.map(u32::from_be_bytes).unwrap_or(0);
        if ver > self.schema.version {
            return Err(StoreError::TooNew { found: ver, supported: self.schema.version });
        }
        drop(meta);
        txn.commit()?;

        while ver < self.schema.version {
            let to = ver + 1;
            let m = self
                .schema
                .migrations
                .iter()
                .find(|m| m.to == to)
                .ok_or(StoreError::MissingMigration(to))?;
            let w = self.begin_write()?;
            // Tables declared now but missing in the file are created before the migration runs.
            for t in self.schema.tables {
                w.txn.create_table(Some(t.name), flags(t))?;
            }
            (m.run)(&w)?;
            let meta = w.txn.open_table(Some(META))?;
            w.txn.put(&meta, META_VERSION, to.to_be_bytes(), WriteFlags::UPSERT)?;
            drop(meta);
            w.commit()?;
            ver = to;
        }
        // Tables declared by this version but missing from an older file (added without a
        // version bump) are created now, so a newer build can always use them.
        let txn = self.db.begin_rw_txn()?;
        for t in self.schema.tables {
            txn.create_table(Some(t.name), flags(t))?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn version(&self) -> Result<u32> {
        let txn = self.db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        let v: Option<[u8; 4]> = txn.get(&meta, META_VERSION)?;
        Ok(v.map(u32::from_be_bytes).unwrap_or(0))
    }

    /// Run `f` in a read transaction (a consistent snapshot; never blocks writers).
    /// libmdbx's page-operation counters for this file since it was opened (read only; for
    /// figures): pages made new, copied on write, split, spilled out of a write's memory and
    /// read back in, and prefaulted. None when the build keeps none.
    pub fn page_ops(&self) -> Option<PageOps> {
        let mut info = std::mem::MaybeUninit::<mdbx_sys::MDBX_envinfo>::zeroed();
        let rc = unsafe { mdbx_sys::mdbx_env_info_ex(self.db.ptr().0, std::ptr::null(), info.as_mut_ptr(), std::mem::size_of::<mdbx_sys::MDBX_envinfo>()) };
        if rc != 0 {
            return None;
        }
        let o = unsafe { info.assume_init() }.mi_pgop_stat;
        Some(PageOps { newly: o.newly, cow: o.cow, split: o.split, spill: o.spill, unspill: o.unspill, prefault: o.prefault })
    }

    pub fn read<T>(&self, f: impl FnOnce(&ReadTxn) -> Result<T>) -> Result<T> {
        let r = ReadTxn { txn: self.db.begin_ro_txn()?, schema: self.schema, id: self.id, vlog: self.vlog.as_ref() };
        f(&r)
    }

    /// Run `f` in a write transaction. Commits if `f` returns Ok, aborts otherwise.
    pub fn write<T>(&self, f: impl FnOnce(&WriteTxn) -> Result<T>) -> Result<T> {
        let w = self.begin_write()?;
        let out = f(&w)?;
        w.commit()?;
        Ok(out)
    }

    /// Flush every commit to disk now (a SafeNoSync file's last commits included), so the next
    /// open, read-only ones too, finds a steady state with nothing to recover.
    pub fn sync(&self) -> Result<()> {
        if let Some(v) = &self.vlog {
            v.sync()?;
        }
        self.db.sync(true)?;
        Ok(())
    }

    /// A write transaction committed by hand ([`WriteTxn::commit`]); dropped uncommitted,
    /// it is aborted. For copies too big for one transaction.
    pub fn begin_write(&self) -> Result<WriteTxn<'_>> {
        let vlog = self.vlog.as_ref();
        Ok(WriteTxn { txn: self.db.begin_rw_txn()?, schema: self.schema, id: self.id, vlog, guard: Guard { vlog, armed: std::cell::Cell::new(true) } })
    }

    /// The flat body files this database uses, if any (crate::vlog).
    pub fn vlog(&self) -> Option<&VLog> {
        self.vlog.as_ref()
    }

    /// Add-on tables present in this file, with whether each is a dup table.
    pub fn addon_defs(&self) -> Result<Vec<(String, bool)>> {
        let txn = self.db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        let mut c = txn.cursor(&meta)?;
        let mut out = Vec::new();
        let mut cur: Option<(Vec<u8>, Vec<u8>)> = c.set_range(b"addon:")?;
        while let Some((k, v)) = cur {
            if !k.starts_with(b"addon:") {
                break;
            }
            out.push((String::from_utf8_lossy(&k[6..]).into_owned(), v.first() == Some(&1)));
            cur = c.next()?;
        }
        Ok(out)
    }

    /// Create an add-on table (e.g. `ord.v1.insc`) if it does not exist yet. Add-on tables
    /// are derived indexes: built by replaying stored blocks, dropped with [`Store::drop_table`].
    pub fn add_table(&self, def: TableDef) -> Result<()> {
        if !ADDON_PREFIXES.iter().any(|p| def.name.starts_with(p)) {
            return Err(StoreError::UnknownTable(def.name.into()));
        }
        let txn = self.db.begin_rw_txn()?;
        txn.create_table(Some(def.name), flags(&def))?;
        let meta = txn.open_table(Some(META))?;
        let k = format!("addon:{}", def.name);
        txn.put(&meta, k.as_bytes(), [def.dup as u8], WriteFlags::UPSERT)?;
        drop(meta);
        txn.commit()?;
        Ok(())
    }

    /// Remove an add-on table and all its data.
    pub fn drop_table(&self, name: &str) -> Result<()> {
        if !ADDON_PREFIXES.iter().any(|p| name.starts_with(p)) {
            return Err(StoreError::UnknownTable(name.into()));
        }
        let txn = self.db.begin_rw_txn()?;
        if let Ok(t) = txn.open_table(Some(name)) {
            txn.clear_table(&t)?;
        }
        let meta = txn.open_table(Some(META))?;
        let _ = txn.del(&meta, format!("addon:{name}").as_bytes(), None)?;
        drop(meta);
        txn.commit()?;
        Ok(())
    }

    /// Add-on tables present in this file.
    pub fn addon_tables(&self) -> Result<Vec<String>> {
        let txn = self.db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        let mut c = txn.cursor(&meta)?;
        let mut out = Vec::new();
        let mut cur: Option<(Vec<u8>, Vec<u8>)> = c.set_range(b"addon:")?;
        while let Some((k, _)) = cur {
            if !k.starts_with(b"addon:") {
                break;
            }
            out.push(String::from_utf8_lossy(&k[6..]).into_owned());
            cur = c.next()?;
        }
        Ok(out)
    }

    /// (table, entries, bytes on disk) for every declared and add-on table.
    pub fn table_sizes(&self) -> Result<Vec<(String, u64, u64)>> {
        let txn = self.db.begin_ro_txn()?;
        let mut names: Vec<String> = self.schema.tables.iter().map(|t| t.name.to_string()).collect();
        names.extend(self.addon_tables()?);
        let mut out = Vec::new();
        for n in names {
            let Ok(t) = txn.open_table(Some(&n)) else { continue };
            let st = txn.table_stat(&t)?;
            let pages = st.leaf_pages() + st.branch_pages() + st.overflow_pages();
            if std::env::var_os("ARCADE_STAT_DEBUG").is_some() {
                eprintln!("{n}: page {} depth {} leaf {} branch {} overflow {}", st.page_size(), st.depth(), st.leaf_pages(), st.branch_pages(), st.overflow_pages());
            }
            out.push((n, st.entries() as u64, pages as u64 * st.page_size() as u64));
        }
        Ok(out)
    }

    /// Write a compacted copy of the database to `dest` (a consistent snapshot; pages are
    /// packed densely and free space dropped). Safe while the database is in use.
    pub fn compact_copy(&self, dest: impl AsRef<Path>) -> Result<()> {
        let c = std::ffi::CString::new(dest.as_ref().as_os_str().as_encoded_bytes())
            .map_err(|_| StoreError::Other("bad path".into()))?;
        if let Some(v) = &self.vlog {
            if !v.default_dir {
                return Err(StoreError::Other("copying a database whose body files are in another folder isn't supported yet".into()));
            }
        }
        let rc = unsafe { mdbx_sys::mdbx_env_copy(self.db.ptr().0, c.as_ptr(), mdbx_sys::MDBX_CP_COMPACT as _) };
        if rc != 0 {
            return Err(StoreError::Other(format!("mdbx_env_copy failed: {rc}")));
        }
        // After the snapshot: the files only grow past what it points at, and the copy's first
        // open cuts off anything past its recorded end.
        if let Some(v) = &self.vlog {
            v.copy_to(&vlog::default_dir(dest.as_ref()))?;
        }
        Ok(())
    }

    /// Number of entries in a table.
    pub fn count(&self, table: &str) -> Result<u64> {
        self.read(|r| {
            check(r.schema, table)?;
            let t = r.txn.open_table(Some(table))?;
            Ok(r.txn.table_stat(&t)?.entries() as u64)
        })
    }
}

fn flags(t: &TableDef) -> TableFlags {
    if t.dup { TableFlags::DUP_SORT } else { TableFlags::empty() }
}

fn check(schema: &Schema, table: &str) -> Result<()> {
    if schema.tables.iter().any(|t| t.name == table) || ADDON_PREFIXES.iter().any(|p| table.starts_with(p)) {
        Ok(())
    } else {
        Err(StoreError::UnknownTable(table.into()))
    }
}

macro_rules! read_methods {
    () => {
        /// The open database this transaction belongs to (Store::id).
        pub fn store_id(&self) -> usize {
            self.id
        }

        /// Value for `key`, if any (first value for a dup table).
        pub fn get(&self, table: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let v: Option<Vec<u8>> = self.txn.get(&t, key)?;
            v.map(|v| self.res(table, v)).transpose()
        }

        /// A row's value as stored, or the bytes its body-file pointer stands for (crate::vlog).
        fn res(&self, table: &str, v: Vec<u8>) -> Result<Vec<u8>> {
            match self.vlog {
                Some(l) if vlog::is_ptr(&v) && vlog::TABLES.contains(&table) => l.resolve(table, &v),
                _ => Ok(v),
            }
        }

        fn stored_len(&self, table: &str, v: &[u8]) -> usize {
            if self.vlog.is_some() && vlog::is_ptr(v) && vlog::TABLES.contains(&table) { vlog::ptr_len(v) as usize } else { v.len() }
        }

        pub fn contains(&self, table: &str, key: &[u8]) -> Result<bool> {
            Ok(self.get(table, key)?.is_some())
        }

        /// All (key, value) pairs whose key starts with `prefix`, in key order.
        /// For dup tables every value of every matching key is returned.
        pub fn scan_prefix(&self, table: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
            self.scan_prefix_limit(table, prefix, usize::MAX)
        }

        pub fn scan_prefix_limit(
            &self,
            table: &str,
            prefix: &[u8],
            limit: usize,
        ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let mut c = self.txn.cursor(&t)?;
            let mut out = Vec::new();
            let mut cur: Option<(Vec<u8>, Vec<u8>)> = c.set_range(prefix)?;
            while let Some((k, v)) = cur {
                if !k.starts_with(prefix) || out.len() >= limit {
                    break;
                }
                out.push((k, self.res(table, v)?));
                cur = c.next()?;
            }
            Ok(out)
        }

        /// Sum key + value lengths of up to `limit` entries under `prefix`, starting after
        /// `after` (exclusive) when given. Returns (rows, bytes, last key seen) so a caller
        /// can walk a big table in short read transactions.
        pub fn sum_prefix(
            &self,
            table: &str,
            prefix: &[u8],
            after: Option<&[u8]>,
            limit: usize,
        ) -> Result<(u64, u64, Option<Vec<u8>>)> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let mut c = self.txn.cursor(&t)?;
            let mut cur: Option<(std::borrow::Cow<[u8]>, std::borrow::Cow<[u8]>)> = c.set_range(after.unwrap_or(prefix))?;
            if let (Some(a), Some((k, _))) = (after, &cur) {
                if k.as_ref() == a {
                    cur = c.next()?;
                }
            }
            let (mut rows, mut bytes, mut last) = (0u64, 0u64, None);
            while let Some((k, v)) = cur {
                if !k.starts_with(prefix) {
                    return Ok((rows, bytes, None));
                }
                rows += 1;
                bytes += (k.len() + self.stored_len(table, &v)) as u64;
                if rows as usize >= limit {
                    last = Some(k.to_vec());
                    break;
                }
                cur = c.next()?;
            }
            Ok((rows, bytes, last))
        }

        /// Up to `limit` entries under `prefix`, starting after `after` (exclusive) when given:
        /// for walking a big range in short transactions.
        pub fn scan_after(
            &self,
            table: &str,
            prefix: &[u8],
            after: Option<&[u8]>,
            limit: usize,
        ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let mut c = self.txn.cursor(&t)?;
            let mut cur: Option<(Vec<u8>, Vec<u8>)> = c.set_range(after.unwrap_or(prefix))?;
            if let (Some(a), Some((k, _))) = (after, &cur) {
                if k.as_slice() == a {
                    cur = c.next()?;
                }
            }
            let mut out = Vec::new();
            while let Some((k, v)) = cur {
                if !k.starts_with(prefix) || out.len() >= limit {
                    break;
                }
                out.push((k, self.res(table, v)?));
                cur = c.next()?;
            }
            Ok(out)
        }

        /// Every (key, value) under `prefix` in key order (each value of a dup key), handed to
        /// `f` without copying; `f` returns false to stop. For streaming a big range in one
        /// snapshot (copies of a table family).
        pub fn for_each_prefix(&self, table: &str, prefix: &[u8], mut f: impl FnMut(&[u8], &[u8]) -> Result<bool>) -> Result<()> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let mut c = self.txn.cursor(&t)?;
            let mut cur: Option<(std::borrow::Cow<[u8]>, std::borrow::Cow<[u8]>)> = c.set_range(prefix)?;
            while let Some((k, v)) = cur {
                if !k.starts_with(prefix) {
                    break;
                }
                let go = if self.vlog.is_some() && vlog::is_ptr(&v) && vlog::TABLES.contains(&table) {
                    f(&k, &self.res(table, v.to_vec())?)?
                } else {
                    f(&k, &v)?
                };
                if !go {
                    break;
                }
                cur = c.next()?;
            }
            Ok(())
        }

        /// Last (greatest) entry whose key starts with `prefix`.
        pub fn last_with_prefix(&self, table: &str, prefix: &[u8]) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
            check(self.schema, table)?;
            let t = self.txn.open_table(Some(table))?;
            let mut c = self.txn.cursor(&t)?;
            // Seek past the prefix range, then step back once.
            let mut upper = prefix.to_vec();
            let found = loop {
                match upper.pop() {
                    None => break c.last::<Vec<u8>, Vec<u8>>()?,
                    Some(0xff) => continue,
                    Some(b) => {
                        upper.push(b + 1);
                        break match c.set_range::<Vec<u8>, Vec<u8>>(&upper)? {
                            Some(_) => c.prev()?,
                            None => c.last()?,
                        };
                    }
                }
            };
            found.filter(|(k, _)| k.starts_with(prefix)).map(|(k, v)| Ok((k, self.res(table, v)?))).transpose()
        }
    };
}

pub struct ReadTxn<'db> {
    txn: Transaction<'db, RO, NoWriteMap>,
    schema: &'static Schema,
    id: usize,
    vlog: Option<&'db VLog>,
}

impl ReadTxn<'_> {
    read_methods!();
}

pub struct WriteTxn<'db> {
    txn: Transaction<'db, RW, NoWriteMap>,
    schema: &'static Schema,
    id: usize,
    vlog: Option<&'db VLog>,
    /// Cuts this transaction's body bytes off again unless it commits.
    guard: Guard<'db>,
}

struct Guard<'db> {
    vlog: Option<&'db VLog>,
    armed: std::cell::Cell<bool>,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let (true, Some(v)) = (self.armed.get(), self.vlog) {
            v.rollback();
        }
    }
}

/// Rename a database file and, when it keeps block bodies beside it (crate::vlog), its body folder too.
pub fn rename_db(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)?;
    let (fb, tb) = (vlog::default_dir(from), vlog::default_dir(to));
    if fb.exists() {
        if tb.exists() {
            std::fs::remove_dir_all(&tb)?;
        }
        std::fs::rename(fb, tb)?;
    }
    Ok(())
}

/// Delete a database file and the body folder beside it, if any.
pub fn remove_db(path: &Path) -> std::io::Result<()> {
    let r = std::fs::remove_file(path);
    let b = vlog::default_dir(path);
    if b.exists() {
        std::fs::remove_dir_all(b)?;
    }
    r
}

/// Open the body files of a database that uses them, or start them for a chain file when
/// `ARCADE_FLAT_BODIES` is set (`1`: beside the file; a folder: `<folder>/<chain folder name>`).
fn vlog_setup(db: &Database<NoWriteMap>, path: &Path, schema: &Schema, read_only: bool, want: Option<Option<PathBuf>>, lazy: bool) -> Result<Option<VLog>> {
    if !schema.tables.iter().any(|t| vlog::TABLES.contains(&t.name)) {
        return Ok(None);
    }
    let (end, dir) = {
        let txn = db.begin_ro_txn()?;
        match txn.open_table(Some(META)) {
            Ok(meta) => {
                let end: Option<Vec<u8>> = txn.get(&meta, vlog::END_KEY)?;
                let dir: Option<Vec<u8>> = txn.get(&meta, vlog::DIR_KEY)?;
                (end.and_then(|b| vlog::decode_end(&b)), dir.map(|d| PathBuf::from(String::from_utf8_lossy(&d).into_owned())))
            }
            Err(_) => (None, None),
        }
    };
    if let Some(end) = end {
        let default = dir.is_none();
        let dir = dir.unwrap_or_else(|| vlog::default_dir(path));
        return Ok(Some(VLog::open(dir, default, Some(end), read_only, lazy)?));
    }
    if read_only {
        return Ok(None);
    }
    if let Some(want) = want {
        return Ok(Some(match want {
            None => VLog::open(vlog::default_dir(path), true, None, false, lazy)?,
            Some(d) => VLog::open(d, false, None, false, lazy)?,
        }));
    }
    match std::env::var("ARCADE_FLAT_BODIES").ok().filter(|v| !v.is_empty() && v != "0") {
        None => Ok(None),
        Some(v) if v == "1" => Ok(Some(VLog::open(vlog::default_dir(path), true, None, false, lazy)?)),
        Some(v) => {
            let name = path.parent().and_then(|p| p.file_name()).map(|n| n.to_os_string()).unwrap_or_else(|| "chain".into());
            Ok(Some(VLog::open(PathBuf::from(v).join(name), false, None, false, lazy)?))
        }
    }
}

impl WriteTxn<'_> {
    read_methods!();

    /// Insert or replace (for dup tables: add `value` to the key's set).
    pub fn put(&self, table: &str, key: &[u8], value: &[u8]) -> Result<()> {
        check(self.schema, table)?;
        let p = self.body(table, value)?;
        let value = p.as_ref().map_or(value, |p| &p[..]);
        let t = self.txn.open_table(Some(table))?;
        self.txn.put(&t, key, value, WriteFlags::UPSERT)?;
        Ok(())
    }

    /// Put rows in ascending key order, each past the table's last key (bulk loads: pages are
    /// filled and never split). Falls back to an ordinary put for a key that isn't past the end.
    pub fn append(&self, table: &str, key: &[u8], value: &[u8]) -> Result<()> {
        check(self.schema, table)?;
        let p = self.body(table, value)?;
        let value = p.as_ref().map_or(value, |p| &p[..]);
        let t = self.txn.open_table(Some(table))?;
        match self.txn.put(&t, key, value, WriteFlags::APPEND) {
            Ok(()) => Ok(()),
            Err(libmdbx::Error::KeyMismatch) | Err(libmdbx::Error::KeyExist) => {
                self.txn.put(&t, key, value, WriteFlags::UPSERT)?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Like [`WriteTxn::append`] for a dup table: rows in ascending (key, value) order.
    pub fn append_dup(&self, table: &str, key: &[u8], value: &[u8]) -> Result<()> {
        check(self.schema, table)?;
        let t = self.txn.open_table(Some(table))?;
        match self.txn.put(&t, key, value, WriteFlags::APPEND_DUP) {
            Ok(()) => Ok(()),
            Err(libmdbx::Error::KeyMismatch) | Err(libmdbx::Error::KeyExist) => {
                self.txn.put(&t, key, value, WriteFlags::UPSERT)?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// A long value of a body table goes to the body files; the pointer to keep instead.
    fn body(&self, table: &str, value: &[u8]) -> Result<Option<[u8; vlog::PTR_LEN]>> {
        match self.vlog {
            Some(l) if VLog::applies(table, value) => Ok(Some(l.append(value)?)),
            _ => Ok(None),
        }
    }

    /// Commit a transaction from [`Store::begin_write`]. With body files: the bodies first (written
    /// and synced), then the pointers and the log's new end in one mdbx commit.
    pub fn commit(self) -> Result<()> {
        let WriteTxn { txn, vlog, guard, .. } = self;
        if let Some(v) = vlog {
            if let Some(end) = v.prepare_commit()? {
                let meta = txn.open_table(Some(META))?;
                txn.put(&meta, vlog::END_KEY, vlog::encode_end(end), WriteFlags::UPSERT)?;
                if !v.default_dir {
                    txn.put(&meta, vlog::DIR_KEY, v.dir().as_os_str().as_encoded_bytes(), WriteFlags::UPSERT)?;
                }
                drop(meta);
                txn.commit()?;
                v.committed(end);
                guard.armed.set(false);
                return Ok(());
            }
        }
        txn.commit()?;
        guard.armed.set(false);
        Ok(())
    }

    /// Insert only if absent. Returns false if the key already existed.
    pub fn insert_new(&self, table: &str, key: &[u8], value: &[u8]) -> Result<bool> {
        check(self.schema, table)?;
        let t = self.txn.open_table(Some(table))?;
        if self.vlog.is_some() && VLog::applies(table, value) {
            if self.txn.get::<Vec<u8>>(&t, key)?.is_some() {
                return Ok(false);
            }
            self.put(table, key, value)?;
            return Ok(true);
        }
        match self.txn.put(&t, key, value, WriteFlags::NO_OVERWRITE) {
            Ok(()) => Ok(true),
            Err(libmdbx::Error::KeyExist) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Delete a key (all its values for a dup table). Returns whether it existed.
    pub fn del(&self, table: &str, key: &[u8]) -> Result<bool> {
        check(self.schema, table)?;
        let t = self.txn.open_table(Some(table))?;
        Ok(self.txn.del(&t, key, None)?)
    }

    /// Delete one value from a dup table's key.
    pub fn del_dup(&self, table: &str, key: &[u8], value: &[u8]) -> Result<bool> {
        check(self.schema, table)?;
        let t = self.txn.open_table(Some(table))?;
        Ok(self.txn.del(&t, key, Some(value))?)
    }

    /// Remove every entry of a table (used when a derived table is rebuilt).
    pub fn clear(&self, table: &str) -> Result<()> {
        check(self.schema, table)?;
        let t = self.txn.open_table(Some(table))?;
        self.txn.clear_table(&t)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TABLES_V1: &[TableDef] = &[TableDef::plain("t.v1.a"), TableDef::dup("t.v1.d")];
    static SCHEMA_V1: Schema = Schema {
        name: "test",
        version: 1,
        tables: TABLES_V1,
        migrations: &[],
        max_size: 1 << 30,
    };

    static TABLES_V2: &[TableDef] =
        &[TableDef::plain("t.v1.a"), TableDef::dup("t.v1.d"), TableDef::plain("t.v2.b")];
    fn copy_a_to_b(w: &WriteTxn) -> Result<()> {
        for (k, v) in w.scan_prefix("t.v1.a", b"")? {
            w.put("t.v2.b", &k, &v)?;
        }
        Ok(())
    }
    static SCHEMA_V2: Schema = Schema {
        name: "test",
        version: 2,
        tables: TABLES_V2,
        migrations: &[Migration { to: 2, run: copy_a_to_b }],
        max_size: 1 << 30,
    };

    static OTHER: Schema =
        Schema { name: "other", version: 1, tables: TABLES_V1, migrations: &[], max_size: 1 << 30 };

    // The same version as SCHEMA_V1 with one more table (added without a version bump).
    static TABLES_V1_PLUS: &[TableDef] = &[TableDef::plain("t.v1.a"), TableDef::dup("t.v1.d"), TableDef::plain("t.v1.new")];
    static SCHEMA_V1_PLUS: Schema = Schema { name: "test", version: 1, tables: TABLES_V1_PLUS, migrations: &[], max_size: 1 << 30 };

    #[test]
    fn table_added_without_a_version_bump_exists_in_an_older_file() {
        let (_d, p) = tmp();
        {
            let s = Store::open(&p, &SCHEMA_V1).unwrap();
            s.write(|w| w.put("t.v1.a", b"k", b"v")).unwrap();
        }
        let s = Store::open(&p, &SCHEMA_V1_PLUS).unwrap();
        s.write(|w| w.put("t.v1.new", b"x", b"y")).unwrap();
        assert_eq!(s.read(|r| r.get("t.v1.new", b"x")).unwrap(), Some(b"y".to_vec()));
        assert_eq!(s.read(|r| r.get("t.v1.a", b"k")).unwrap(), Some(b"v".to_vec()));
    }

    fn tmp() -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.mdbx");
        (d, p)
    }

    #[test]
    fn put_get_scan_last() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        s.write(|w| {
            for i in 0u32..10 {
                w.put("t.v1.a", &KeyBuf::new().u8(1).u32(i).done(), &[i as u8])?;
            }
            w.put("t.v1.a", &KeyBuf::new().u8(2).u32(0).done(), b"other")?;
            Ok(())
        })
        .unwrap();
        s.read(|r| {
            assert_eq!(r.get("t.v1.a", &KeyBuf::new().u8(1).u32(3).done())?, Some(vec![3]));
            assert_eq!(r.scan_prefix("t.v1.a", &[1])?.len(), 10);
            let (k, v) = r.last_with_prefix("t.v1.a", &[1])?.unwrap();
            assert_eq!(k, KeyBuf::new().u8(1).u32(9).done());
            assert_eq!(v, vec![9]);
            assert!(r.last_with_prefix("t.v1.a", &[3])?.is_none());
            Ok(())
        })
        .unwrap();
        assert_eq!(s.count("t.v1.a").unwrap(), 11);
    }

    #[test]
    fn failed_write_rolls_back() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        let r: Result<()> = s.write(|w| {
            w.put("t.v1.a", b"k", b"v")?;
            Err(StoreError::Other("boom".into()))
        });
        assert!(r.is_err());
        assert_eq!(s.read(|r| r.get("t.v1.a", b"k")).unwrap(), None);
    }

    #[test]
    fn unknown_table_is_refused() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        assert!(matches!(
            s.write(|w| w.put("nope", b"k", b"v")),
            Err(StoreError::UnknownTable(_))
        ));
    }

    #[test]
    fn dup_tables_hold_sets() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        s.write(|w| {
            w.put("t.v1.d", b"k", b"b")?;
            w.put("t.v1.d", b"k", b"a")?;
            w.put("t.v1.d", b"k", b"a")?;
            Ok(())
        })
        .unwrap();
        let vals: Vec<_> =
            s.read(|r| r.scan_prefix("t.v1.d", b"k")).unwrap().into_iter().map(|(_, v)| v).collect();
        assert_eq!(vals, vec![b"a".to_vec(), b"b".to_vec()]);
        s.write(|w| w.del_dup("t.v1.d", b"k", b"a")).unwrap();
        assert_eq!(s.read(|r| r.scan_prefix("t.v1.d", b"k")).unwrap().len(), 1);
    }

    #[test]
    fn insert_new_does_not_overwrite() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        assert!(s.write(|w| w.insert_new("t.v1.a", b"k", b"1")).unwrap());
        assert!(!s.write(|w| w.insert_new("t.v1.a", b"k", b"2")).unwrap());
        assert_eq!(s.read(|r| r.get("t.v1.a", b"k")).unwrap(), Some(b"1".to_vec()));
    }

    #[test]
    fn append_in_order_and_out_of_order() {
        let (_d, p) = tmp();
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        s.write(|w| {
            w.append("t.v1.a", b"b", b"1")?;
            w.append("t.v1.a", b"c", b"2")?;
            w.append("t.v1.a", b"a", b"3")?; // before the end: an ordinary put
            w.append("t.v1.a", b"c", b"4") // the last key again: replaced
        })
        .unwrap();
        let all = s.read(|r| r.scan_prefix("t.v1.a", b"")).unwrap();
        assert_eq!(all, vec![(b"a".to_vec(), b"3".to_vec()), (b"b".to_vec(), b"1".to_vec()), (b"c".to_vec(), b"4".to_vec())]);
    }

    #[test]
    fn migration_runs_once_and_persists() {
        let (_d, p) = tmp();
        {
            let s = Store::open(&p, &SCHEMA_V1).unwrap();
            s.write(|w| w.put("t.v1.a", b"k", b"v")).unwrap();
        }
        {
            let s = Store::open(&p, &SCHEMA_V2).unwrap();
            assert_eq!(s.version().unwrap(), 2);
            assert_eq!(s.read(|r| r.get("t.v2.b", b"k")).unwrap(), Some(b"v".to_vec()));
        }
        // Reopening an up-to-date file is a no-op; opening with the older program is refused.
        Store::open(&p, &SCHEMA_V2).unwrap();
        assert!(matches!(Store::open(&p, &SCHEMA_V1), Err(StoreError::TooNew { .. })));
    }

    #[test]
    fn wrong_schema_is_refused() {
        let (_d, p) = tmp();
        drop(Store::open(&p, &SCHEMA_V1).unwrap());
        assert!(matches!(Store::open(&p, &OTHER), Err(StoreError::WrongSchema { .. })));
    }

    #[test]
    fn addon_tables_come_and_go() {
        let (_d, p) = tmp();
        {
            let s = Store::open(&p, &SCHEMA_V1).unwrap();
            assert!(s.add_table(TableDef::plain("nope.v1.x")).is_err());
            s.add_table(TableDef::plain("ord.v1.insc")).unwrap();
            s.write(|w| w.put("ord.v1.insc", b"k", b"v")).unwrap();
        }
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        assert_eq!(s.addon_tables().unwrap(), vec!["ord.v1.insc".to_string()]);
        assert_eq!(s.read(|r| r.get("ord.v1.insc", b"k")).unwrap(), Some(b"v".to_vec()));
        s.drop_table("ord.v1.insc").unwrap();
        assert!(s.addon_tables().unwrap().is_empty());
        assert_eq!(s.read(|r| r.get("ord.v1.insc", b"k")).unwrap(), None);
    }

    #[test]
    fn data_survives_reopen() {
        let (_d, p) = tmp();
        {
            let s = Store::open(&p, &SCHEMA_V1).unwrap();
            s.write(|w| w.put("t.v1.a", b"k", b"v")).unwrap();
        }
        let s = Store::open(&p, &SCHEMA_V1).unwrap();
        assert_eq!(s.read(|r| r.get("t.v1.a", b"k")).unwrap(), Some(b"v".to_vec()));
        assert!(p.is_file(), "single-file database");
    }
}

#[cfg(test)]
mod vlog_tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write as _;

    static TABLES: &[TableDef] = &[TableDef::plain("core.v1.block_tx"), TableDef::plain("t.v1.other")];
    static SCHEMA: Schema = Schema { name: "chain", version: 1, tables: TABLES, migrations: &[], max_size: 1 << 30 };
    const T: &str = "core.v1.block_tx";

    fn val(i: u32, len: usize) -> Vec<u8> {
        (0..len).map(|j| (i as usize * 31 + j) as u8).collect()
    }
    fn dir_bytes(d: &Path) -> u64 {
        std::fs::read_dir(d).unwrap().flatten().map(|e| e.metadata().unwrap().len()).sum()
    }
    fn open(p: &Path) -> Store {
        Store::open_bodies(p, &SCHEMA, true, Some(None)).unwrap()
    }

    #[test]
    fn long_values_move_out_and_read_back() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        s.write(|w| {
            w.put(T, b"k1", &val(1, 10))?; // short: stays in the row
            w.put(T, b"k2", &val(2, 500))?;
            w.append(T, b"k3", &val(3, 300))?;
            assert!(w.insert_new(T, b"k4", &val(4, 200))?);
            assert!(!w.insert_new(T, b"k4", &val(5, 200))?);
            w.put("t.v1.other", b"o", &val(6, 500))?; // not a body table
            // Read back inside the same transaction (from the buffer).
            assert_eq!(w.get(T, b"k2")?.unwrap(), val(2, 500));
            Ok(())
        })
        .unwrap();
        let bdir = vlog::default_dir(&std::fs::canonicalize(&p).unwrap());
        assert_eq!(dir_bytes(&bdir), 500 + 300 + 200);
        s.read(|r| {
            assert_eq!(r.get(T, b"k1")?.unwrap(), val(1, 10));
            assert_eq!(r.get(T, b"k4")?.unwrap(), val(4, 200));
            let rows = r.scan_prefix(T, b"k")?;
            assert_eq!(rows.iter().map(|(_, v)| v.len()).collect::<Vec<_>>(), vec![10, 500, 300, 200]);
            assert_eq!(r.scan_after(T, b"k", Some(b"k2"), 10)?[0].1, val(3, 300));
            assert_eq!(r.last_with_prefix(T, b"k")?.unwrap().1, val(4, 200));
            let mut seen = Vec::new();
            r.for_each_prefix(T, b"k", |_, v| {
                seen.push(v.to_vec());
                Ok(true)
            })?;
            assert_eq!(seen[1], val(2, 500));
            let (rows, bytes, _) = r.sum_prefix(T, b"k", None, 100)?;
            assert_eq!((rows, bytes), (4, 8 + 10 + 500 + 300 + 200));
            assert_eq!(r.get("t.v1.other", b"o")?.unwrap(), val(6, 500));
            Ok(())
        })
        .unwrap();
        drop(s);
        // Kept on reopen without asking, and read-only opens resolve too.
        let s = Store::open(&p, &SCHEMA).unwrap();
        assert!(s.vlog().is_some());
        assert_eq!(s.read(|r| r.get(T, b"k3")).unwrap().unwrap(), val(3, 300));
        drop(s);
        let ro = Store::open_readonly(&p, &SCHEMA).unwrap();
        assert_eq!(ro.read(|r| r.get(T, b"k2")).unwrap().unwrap(), val(2, 500));
    }

    #[test]
    fn an_aborted_write_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        s.write(|w| w.put(T, b"a", &val(1, 100))).unwrap();
        let bdir = s.vlog().unwrap().dir().to_path_buf();
        let r: Result<()> = s.write(|w| {
            w.put(T, b"b", &val(2, 3000))?;
            w.put(T, b"c", &val(3, 3000))?; // rolls into a second file (FILE_MAX 4096 in tests)
            Err(StoreError::Other("no".into()))
        });
        assert!(r.is_err());
        assert_eq!(dir_bytes(&bdir), 100);
        assert_eq!(std::fs::read_dir(&bdir).unwrap().count(), 1);
        assert!(s.read(|r| r.get(T, b"b")).unwrap().is_none());
        // A begin_write dropped uncommitted rolls back too.
        {
            let w = s.begin_write().unwrap();
            w.put(T, b"d", &val(4, 700)).unwrap();
        }
        assert_eq!(dir_bytes(&bdir), 100);
        s.write(|w| w.put(T, b"e", &val(5, 100))).unwrap();
        assert_eq!(s.read(|r| r.get(T, b"e")).unwrap().unwrap(), val(5, 100));
        assert_eq!(s.read(|r| r.get(T, b"a")).unwrap().unwrap(), val(1, 100));
    }

    #[test]
    fn a_crash_after_the_body_write_is_cut_off_on_open() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        s.write(|w| w.put(T, b"a", &val(1, 900))).unwrap();
        let bdir = s.vlog().unwrap().dir().to_path_buf();
        drop(s);
        // Bytes that reached the file but whose commit never happened (and a stray later file).
        let mut f = OpenOptions::new().append(true).open(bdir.join("00000001.dat")).unwrap();
        f.write_all(&[7u8; 1234]).unwrap();
        std::fs::write(bdir.join("00000002.dat"), [9u8; 50]).unwrap();
        let s = Store::open(&p, &SCHEMA).unwrap();
        assert_eq!(dir_bytes(&bdir), 900);
        assert!(!bdir.join("00000002.dat").exists());
        assert_eq!(s.read(|r| r.get(T, b"a")).unwrap().unwrap(), val(1, 900));
        s.write(|w| w.put(T, b"b", &val(2, 900))).unwrap();
        assert_eq!(s.read(|r| r.get(T, b"b")).unwrap().unwrap(), val(2, 900));
    }

    #[test]
    fn files_shorter_than_the_database_says_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        s.write(|w| w.put(T, b"a", &val(1, 900))).unwrap();
        let bdir = s.vlog().unwrap().dir().to_path_buf();
        drop(s);
        OpenOptions::new().write(true).open(bdir.join("00000001.dat")).unwrap().set_len(100).unwrap();
        assert!(Store::open(&p, &SCHEMA).is_err());
    }

    #[test]
    fn damaged_bytes_are_reported_not_served() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        s.write(|w| w.put(T, b"a", &val(1, 900))).unwrap();
        let mut f = OpenOptions::new().write(true).open(s.vlog().unwrap().dir().join("00000001.dat")).unwrap();
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(10)).unwrap();
        f.write_all(&[0xaa]).unwrap();
        assert!(s.read(|r| r.get(T, b"a")).is_err());
    }

    #[test]
    fn many_files_reopen_and_copy() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = open(&p);
        for b in 0..5u32 {
            s.write(|w| {
                for i in 0..10u32 {
                    w.put(T, &(b * 100 + i).to_be_bytes(), &val(b * 100 + i, 700 + i as usize))?;
                }
                Ok(())
            })
            .unwrap();
        }
        let bdir = s.vlog().unwrap().dir().to_path_buf();
        assert!(std::fs::read_dir(&bdir).unwrap().count() > 5);
        let check = |s: &Store| {
            for b in 0..5u32 {
                for i in 0..10u32 {
                    let k = b * 100 + i;
                    assert_eq!(s.read(|r| r.get(T, &k.to_be_bytes())).unwrap().unwrap(), val(k, 700 + i as usize));
                }
            }
        };
        check(&s);
        let copy = d.path().join("copy.mdbx");
        s.compact_copy(&copy).unwrap();
        drop(s);
        check(&Store::open(&p, &SCHEMA).unwrap());
        check(&Store::open(&copy, &SCHEMA).unwrap());
    }

    #[test]
    fn bodies_in_another_folder() {
        let d = tempfile::tempdir().unwrap();
        let big = tempfile::tempdir().unwrap();
        let p = d.path().join("chain.mdbx");
        let s = Store::open_bodies(&p, &SCHEMA, false, Some(Some(big.path().join("ltc")))).unwrap();
        s.write(|w| w.put(T, b"a", &val(1, 900))).unwrap();
        assert_eq!(dir_bytes(&big.path().join("ltc")), 900);
        assert!(s.compact_copy(d.path().join("copy.mdbx")).is_err());
        drop(s);
        let s = Store::open(&p, &SCHEMA).unwrap();
        assert_eq!(s.vlog().unwrap().dir(), big.path().join("ltc"));
        assert_eq!(s.read(|r| r.get(T, b"a")).unwrap().unwrap(), val(1, 900));
    }
}
