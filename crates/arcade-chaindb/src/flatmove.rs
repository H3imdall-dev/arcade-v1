//! `arcaded chain-flatten`: move an installed chain's block bodies out of its chain.mdbx into flat
//! body files (docs/FLATBODIES.md, "Moving an existing chain"), with the arcade stopped.
//!
//! 1. **Copy** (arcade_store::flatten::copy): every table of the chain's file, in key order, into
//!    `<db dir>/chain.mdbx.flat-part`; block bodies go to the body folder, the rows keep pointers. The
//!    new file is written densely by appends, so it is also the compaction. Resumable at any point.
//! 2. **Verify** (arcade_store::flatten::verify): row counts, every row and body read back into the
//!    copy's digests (each body against its length and CRC), the bodies' total, a random sample read
//!    from both files.
//! 3. **Swap** (only with `--swap`): the original stays as it is, under another name (a hard link made
//!    before the new file is renamed over `chain.mdbx`, so `chain.mdbx` is always one whole file), or,
//!    with the database in another folder, in its own folder (the chain's place file is rewritten).
//!    The rollback is printed and written beside the new file.
//!
//! The source is only ever read (opened read-only). The arcade's lock is held throughout, so the
//! arcade can't start (and change the source) while this runs.

use crate::db::chain_dir_name;
use crate::schema::*;
use arcade_store::flatten::{self, Note, State};
use arcade_store::{vlog, Store};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const USAGE: &str = "usage: arcaded chain-flatten --chain KEY [--home DIR] [--db-dir DIR] [--bodies-dir DIR] [--swap] [--samples N]

Moves an installed chain's block bodies out of its chain.mdbx into flat body files and compacts
the file (docs/FLATBODIES.md). Run it with the arcade stopped: it takes the arcade's lock.

  --chain KEY        the chain (e.g. ltc)
  --home DIR         the arcade's folder (default: $ARCADE_HOME, else the usual place)
  --db-dir DIR       put the new chain.mdbx in DIR (default: where the chain is now). Another folder
                     becomes the chain's folder: its index/ and journals/ folders are copied there
                     and the chain's place file is pointed at it on --swap
  --bodies-dir DIR   put the body files in DIR/<key> (default: <db dir>/chain.mdbx.bodies)
  --swap             after the check, switch the chain to the new file (without it: stop when ready)
  --samples N        rows read from both files and compared at the end of the check (default 4000)

Run it again after a stop (Ctrl-C, kill, power cut): it goes on where it was. The original file is
never changed; the switch keeps it, and the rollback is printed.
";

struct Opts {
    home: PathBuf,
    chain: String,
    db_dir: Option<PathBuf>,
    bodies_dir: Option<PathBuf>,
    swap: bool,
    samples: usize,
}

/// Run the command with the arguments after `chain-flatten`. Returns the exit code.
pub fn cli(args: &[String], default_home: PathBuf) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return 0;
    }
    let opt = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    let known = ["--chain", "--home", "--db-dir", "--bodies-dir", "--samples"];
    let mut i = 0;
    while i < args.len() {
        if known.contains(&args[i].as_str()) {
            i += 2;
            continue;
        }
        if args[i] != "--swap" {
            eprint!("chain-flatten: unknown option {}\n{USAGE}", args[i]);
            return 2;
        }
        i += 1;
    }
    let Some(chain) = opt("--chain") else {
        eprint!("{USAGE}");
        return 2;
    };
    let o = Opts {
        // Absolute, so the rollback printed (and written down) works from any folder.
        home: canon(&opt("--home").map(PathBuf::from).unwrap_or(default_home)),
        chain,
        db_dir: opt("--db-dir").map(|d| std::path::absolute(&d).unwrap_or_else(|_| PathBuf::from(d))),
        bodies_dir: opt("--bodies-dir").map(|d| std::path::absolute(&d).unwrap_or_else(|_| PathBuf::from(d))),
        swap: args.iter().any(|a| a == "--swap"),
        samples: opt("--samples").and_then(|v| v.parse().ok()).unwrap_or(4000),
    };
    match run(&o) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("chain-flatten: {e}");
            1
        }
    }
}

fn gb(b: u64) -> String {
    format!("{:.2} GB", b as f64 / 1e9)
}

fn dur(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, s / 60 % 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn q(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

fn lck_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push("-lck");
    PathBuf::from(s)
}

/// Bytes in a folder tree.
fn tree_bytes(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => tree_bytes(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

/// The nearest existing folder at or above `p`.
fn existing(p: &Path) -> PathBuf {
    let mut p = p.to_path_buf();
    while !p.exists() {
        match p.parent() {
            Some(q) if !q.as_os_str().is_empty() => p = q.to_path_buf(),
            _ => break,
        }
    }
    p
}

#[cfg(unix)]
fn same_drive(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(existing(a)), std::fs::metadata(existing(b))) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => false,
    }
}
#[cfg(not(unix))]
fn same_drive(a: &Path, b: &Path) -> bool {
    existing(a).components().next() == existing(b).components().next()
}

fn ino(p: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        std::fs::metadata(p).ok().map(|m| std::os::unix::fs::MetadataExt::ino(&m))
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        None
    }
}

fn sync_dir(d: &Path) {
    #[cfg(unix)]
    if let Ok(f) = std::fs::File::open(d) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = d;
}

/// The body files of a folder (`NNNNNNNN.dat`).
fn body_files(d: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(d) else { return Vec::new() };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "dat") && p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.len() == 8 && s.bytes().all(|c| c.is_ascii_digit())))
        .collect()
}

/// A progress line every few seconds: where, how much, how fast, how long still.
struct Progress {
    t0: Instant,
    frac0: Option<f64>,
}

impl Progress {
    fn new() -> Self {
        Progress { t0: Instant::now(), frac0: None }
    }
    fn say(&mut self, n: &Note) {
        let f0 = *self.frac0.get_or_insert(n.frac);
        let secs = self.t0.elapsed().as_secs_f64().max(0.001);
        let eta = if n.frac > f0 + 1e-6 { secs * (1.0 - n.frac) / (n.frac - f0) } else { f64::NAN };
        println!(
            "{:<6} [{:>2}/{}] {:<26} {:>5.1}%  {} read, {} rows, {:.1} MB/s, elapsed {}, ETA {}",
            n.phase,
            n.table_no,
            n.tables,
            n.table,
            n.frac * 100.0,
            gb(n.bytes),
            n.rows,
            n.bytes as f64 / 1e6 / secs,
            dur(secs),
            if eta.is_finite() { dur(eta) } else { "?".into() }
        );
        let _ = std::io::stdout().flush();
    }
}

fn run(o: &Opts) -> Result<(), String> {
    let t_all = Instant::now();
    let p = arcade_chain::params::by_key(&o.chain).ok_or(format!("unknown chain {}", o.chain))?;
    let c = p.chain_no;
    let name = chain_dir_name(c);
    let chains = o.home.join("chains");
    if !o.home.is_dir() {
        return Err(format!("{} isn't an arcade's folder", o.home.display()));
    }
    // The arcade's own lock: refuse while it runs, and keep it from starting until this ends.
    let lock_path = o.home.join("arcaded.lock");
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&lock_path).map_err(|e| format!("{}: {e}", lock_path.display()))?;
    lock.try_lock().map_err(|_| format!("arcaded is running in {}: stop it first (chain-flatten runs with the arcade stopped)", o.home.display()))?;

    let place_file = chains.join(format!("{name}.place"));
    let placed = std::fs::read_to_string(&place_file).ok().map(|t| PathBuf::from(t.trim())).filter(|p| p.is_absolute());
    let cdir = placed.clone().unwrap_or_else(|| chains.join(&name));
    let orig = cdir.join("chain.mdbx");
    let ddir = o.db_dir.clone().unwrap_or_else(|| cdir.clone());
    std::fs::create_dir_all(&ddir).map_err(|e| format!("{}: {e}", ddir.display()))?;
    let same_dir = canon(&ddir) == canon(&cdir);
    let final_path = ddir.join("chain.mdbx");
    let part = ddir.join("chain.mdbx.flat-part");
    let bodies = match &o.bodies_dir {
        Some(b) => b.join(&name),
        None => vlog::default_dir(&flatten::canon_new(&final_path)),
    };

    if !orig.is_file() {
        return Err(format!("{} has no file of its own at {}", name, orig.display()));
    }
    // Only read: a file whose last writer was killed needs arcaded to start and stop once first.
    let src = Store::open_readonly(&orig, &CHAIN_SCHEMA).map_err(|e| {
        format!("{}: {e}{}", orig.display(), if e.to_string().contains("RECOVER") { " (start arcaded once and stop it, so the file is closed cleanly; then run this again)" } else { "" })
    })?;
    if let Some(dir) = src.bodies_recorded().map_err(|e| e.to_string())? {
        let dir = dir.unwrap_or_else(|| vlog::default_dir(&canon(&orig)));
        println!("{name}: {} already keeps its block bodies in {} (nothing to move).", orig.display(), dir.display());
        let rb = cdir.join("chain.mdbx.rollback.txt");
        if let Ok(t) = std::fs::read_to_string(&rb) {
            println!("Its rollback ({}):\n{t}", rb.display());
        }
        return Ok(());
    }
    let ver = src.version().map_err(|e| e.to_string())?;
    if ver != CHAIN_SCHEMA.version {
        return Err(format!(
            "{} is at chain-file version {ver}, this arcaded at {}: start this arcaded once (it brings the file up to date), stop it, then run this again",
            orig.display(),
            CHAIN_SCHEMA.version
        ));
    }
    let first = src.read(|r| r.scan_prefix_limit(STATE, &[], 1)).map_err(|e| e.to_string())?;
    if first.first().is_some_and(|(k, _)| !k.starts_with(&k_chain(c))) {
        return Err(format!("{} holds another chain's rows (not {name}'s)", orig.display()));
    }
    let src_id = src.identity().map_err(|e| e.to_string())?;
    let orig_bytes = std::fs::metadata(&orig).map(|m| m.len()).unwrap_or(0);
    println!("{name}: {} ({}), {src_id}", orig.display(), gb(orig_bytes));
    println!("  new file: {}   bodies: {}", final_path.display(), bodies.display());

    // Where an earlier run got to.
    let mut st = State::New;
    if part.exists() {
        let (got, recorded) = flatten::probe(&part, &CHAIN_SCHEMA, &src_id).map_err(|e| format!("{}: {e}", part.display()))?;
        st = got;
        if st == State::Stale {
            let old_bodies = match recorded {
                Some(Some(d)) => d,
                Some(None) => vlog::default_dir(&canon(&part)),
                None => bodies.clone(),
            };
            println!("  the copy in {} was made from the file as it was before (the arcade ran since?): starting over", part.display());
            for f in body_files(&old_bodies) {
                std::fs::remove_file(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            }
            let _ = std::fs::remove_dir(&old_bodies);
            arcade_store::remove_db(&part).map_err(|e| format!("{}: {e}", part.display()))?;
            let _ = std::fs::remove_file(lck_of(&part));
            st = State::New;
        } else {
            println!("  going on from an earlier run ({st:?})");
        }
    } else if !same_dir && final_path.exists() {
        // A switch to another folder stopped after the rename: the new file is already there.
        if flatten::probe(&final_path, &CHAIN_SCHEMA, &src_id).map_err(|e| format!("{}: {e}", final_path.display()))?.0 != State::Done {
            return Err(format!("{} already holds a chain.mdbx that isn't this chain's finished copy; move or delete it first", ddir.display()));
        }
        st = State::Done;
    }
    if st == State::New {
        if !body_files(&bodies).is_empty() {
            return Err(format!("{} already holds body files; empty it (or pick another --bodies-dir)", bodies.display()));
        }
        if !same_dir {
            for sub in ["chain.mdbx", crate::ixset::DIR, crate::jfiles::DIR] {
                if ddir.join(sub).exists() {
                    return Err(format!("{} already holds {sub}; pick an empty folder", ddir.display()));
                }
            }
        }
        space_check(&src, &cdir, &ddir, &bodies, same_dir)?;
    }

    let mut times = Vec::new();
    if st != State::Done {
        std::fs::create_dir_all(&bodies).map_err(|e| format!("{}: {e}", bodies.display()))?;
        let bodies_c = canon(&bodies);
        let dst = Store::open_bodies(&part, &CHAIN_SCHEMA, false, Some(Some(bodies_c.clone()))).map_err(|e| format!("{}: {e}", part.display()))?;
        let have = dst.vlog().map(|v| canon(v.dir()));
        if have.as_deref() != Some(bodies_c.as_path()) {
            return Err(format!(
                "the copy in {} keeps its bodies in {}: run again with the same --bodies-dir, or delete the copy to start over",
                part.display(),
                have.map(|h| h.display().to_string()).unwrap_or_default()
            ));
        }
        let t = Instant::now();
        let mut pr = Progress::new();
        let mut run_bytes = 0u64;
        let sums = flatten::copy(&src, &dst, &src_id, &mut |n| {
            run_bytes = n.bytes;
            pr.say(n)
        })
        .map_err(|e| format!("copy: {e}"))?;
        let copy_secs = t.elapsed().as_secs_f64();
        let (rows, bytes, ptrs, pb) = sums.iter().fold((0u64, 0u64, 0u64, 0u64), |a, s| (a.0 + s.rows, a.1 + s.bytes, a.2 + s.ptrs, a.3 + s.ptr_bytes));
        println!("copied: {rows} rows, {} ({ptrs} block bodies, {} to body files) in {} this run", gb(bytes), gb(pb), dur(copy_secs));
        if run_bytes > 0 {
            times.push(("copy", copy_secs, run_bytes));
        }

        let t = Instant::now();
        let mut pr = Progress::new();
        let v = flatten::verify(&src, &dst, &src_id, o.samples, &mut |n| pr.say(n)).map_err(|e| format!("check FAILED, nothing was switched: {e}"))?;
        let ver_secs = t.elapsed().as_secs_f64();
        println!(
            "checked: {} tables, {} rows, {} read back ({} bodies, {}, each against its CRC), {} sample rows equal in both files, in {}",
            v.tables,
            v.rows,
            gb(v.bytes),
            v.ptrs,
            gb(v.body_bytes),
            v.samples,
            dur(ver_secs)
        );
        times.push(("verify", ver_secs, v.bytes));
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let note = format!("from {} ({src_id}) at unix {secs}: {} rows, {} bytes, {} bodies ({} bytes)", orig.display(), v.rows, v.bytes, v.ptrs, v.body_bytes);
        flatten::finish(&dst, &final_path, &note).map_err(|e| e.to_string())?;
        drop(dst);
    }
    let new_bytes = std::fs::metadata(if part.exists() { &part } else { &final_path }).map(|m| m.len()).unwrap_or(0);
    let body_bytes: u64 = body_files(&bodies).iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    println!("sizes: original {} -> new chain.mdbx {} + body files {}", gb(orig_bytes), gb(new_bytes), gb(body_bytes));
    for (what, secs, bytes) in &times {
        println!("time: {what} {} ({:.1} MB/s of the chain's data)", dur(*secs), *bytes as f64 / 1e6 / secs.max(0.001));
    }

    if !o.swap {
        println!("Ready. The chain still uses {} (unchanged). To switch to the new file, run the same command with --swap.", orig.display());
        return Ok(());
    }
    drop(src);
    let rollback = if same_dir { swap_here(&cdir, &part, &bodies)? } else { swap_folder(&chains, &place_file, placed.as_deref(), &cdir, &ddir, &part, &final_path, &bodies)? };
    let rb = ddir.join("chain.mdbx.rollback.txt");
    let _ = std::fs::write(&rb, &rollback);
    println!("Switched: {name} now uses {} with its block bodies in {}.", final_path.display(), bodies.display());
    println!("{rollback}");
    println!("(also in {})  total {}", rb.display(), dur(t_all.elapsed().as_secs_f64()));
    drop(lock);
    Ok(())
}

/// Whether there's room: the bodies (at most block_tx's pages), the new database (the other tables
/// plus a pointer row per body), and with another folder the index and journal folders.
fn space_check(src: &Store, cdir: &Path, ddir: &Path, bodies: &Path, same_dir: bool) -> Result<(), String> {
    let tabs = src.all_tables().map_err(|e| e.to_string())?;
    let bt = tabs.iter().find(|t| t.name == BLOCK_TX);
    let bodies_need = bt.map_or(0, |t| t.disk_bytes);
    let db_need = tabs.iter().filter(|t| t.name != BLOCK_TX).map(|t| t.disk_bytes).sum::<u64>() + bt.map_or(0, |t| t.entries * 48) + (1 << 30);
    let extra = if same_dir { 0 } else { tree_bytes(&cdir.join(crate::ixset::DIR)) + tree_bytes(&cdir.join(crate::jfiles::DIR)) };
    let free = |p: &Path| free_bytes(&existing(p));
    let (fd, fb) = (free(ddir), free(bodies));
    println!(
        "  space: bodies up to {} (free {}), database about {}{} (free {})",
        gb(bodies_need),
        fb.map(gb).unwrap_or("?".into()),
        gb(db_need),
        if extra > 0 { format!(" + index and journals {}", gb(extra)) } else { String::new() },
        fd.map(gb).unwrap_or("?".into())
    );
    if same_drive(ddir, bodies) {
        if let Some(f) = fd {
            if f < bodies_need + db_need + extra {
                return Err(format!("not enough space on the drive of {}: {} needed, {} free", ddir.display(), gb(bodies_need + db_need + extra), gb(f)));
            }
        }
    } else {
        if let Some(f) = fb {
            if f < bodies_need {
                return Err(format!("not enough space for the bodies in {}: {} needed, {} free", bodies.display(), gb(bodies_need), gb(f)));
            }
        }
        if let Some(f) = fd {
            if f < db_need + extra {
                return Err(format!("not enough space for the database in {}: {} needed, {} free", ddir.display(), gb(db_need + extra), gb(f)));
            }
        }
    }
    Ok(())
}

/// The new file takes `chain.mdbx`'s name in the same folder. The original is first linked to
/// `chain.mdbx.inline-<time>` (the same file under a second name), then the new one is renamed
/// over `chain.mdbx`: one atomic step, so `chain.mdbx` is always one whole file, old or new.
fn swap_here(cdir: &Path, part: &Path, bodies: &Path) -> Result<String, String> {
    let orig = cdir.join("chain.mdbx");
    // A link left by a switch that stopped before its rename is used again.
    let mut keep = None;
    if let (Some(i), Ok(rd)) = (ino(&orig), std::fs::read_dir(cdir)) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("chain.mdbx.inline-") && ino(&e.path()) == Some(i) {
                keep = Some(e.path());
            }
        }
    }
    let keep = match keep {
        Some(k) => k,
        None => {
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let k = cdir.join(format!("chain.mdbx.inline-{secs}"));
            std::fs::hard_link(&orig, &k).map_err(|e| format!("keeping the original as {}: {e} (nothing was switched)", k.display()))?;
            sync_dir(cdir);
            k
        }
    };
    std::fs::rename(part, &orig).map_err(|e| format!("{} -> {}: {e} (nothing was switched; the original is also at {})", part.display(), orig.display(), keep.display()))?;
    sync_dir(cdir);
    let _ = std::fs::remove_file(lck_of(part));
    // The original's lock file: mdbx makes it again for whichever file opens next.
    let _ = std::fs::remove_file(lck_of(&orig));
    Ok(format!(
        "Rollback (with arcaded stopped), back to the original file exactly as it was:\n  mv -f {} {}\n  rm -f {}\n  rm -rf {}\n  rm -f {}\nOnce the new file is good, free the original's space:\n  rm {}",
        q(&keep),
        q(&orig),
        q(&lck_of(&orig)),
        q(bodies),
        q(&cdir.join("chain.mdbx.rollback.txt")),
        q(&keep)
    ))
}

/// The new file goes to its own folder: renamed to `chain.mdbx` there, the chain's index and journal
/// folders copied beside it, then the chain's place file (one atomic rename) points at that folder.
/// The original folder isn't touched.
#[allow(clippy::too_many_arguments)]
fn swap_folder(chains: &Path, place_file: &Path, placed: Option<&Path>, cdir: &Path, ddir: &Path, part: &Path, final_path: &Path, bodies: &Path) -> Result<String, String> {
    if part.exists() {
        std::fs::rename(part, final_path).map_err(|e| format!("{} -> {}: {e}", part.display(), final_path.display()))?;
        let _ = std::fs::remove_file(lck_of(part));
        sync_dir(ddir);
    }
    for sub in [crate::ixset::DIR, crate::jfiles::DIR] {
        let from = cdir.join(sub);
        if !from.is_dir() {
            continue;
        }
        let tmp = ddir.join(format!(".{sub}.flat-copy"));
        let _ = std::fs::remove_dir_all(&tmp);
        println!("copying {} to {} ({})", from.display(), ddir.join(sub).display(), gb(tree_bytes(&from)));
        crate::db::copy_tree(&from, &tmp).map_err(|e| format!("copying {}: {e} (nothing was switched)", from.display()))?;
        if tree_bytes(&tmp) != tree_bytes(&from) {
            return Err(format!("the copy of {} differs in size (nothing was switched)", from.display()));
        }
        let to = ddir.join(sub);
        if to.exists() {
            std::fs::remove_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
        std::fs::rename(&tmp, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    sync_dir(ddir);
    crate::db::write_place(chains, place_file, &canon(ddir)).map_err(|e| e.to_string())?;
    sync_dir(chains);
    let back = match placed {
        Some(p) => format!("printf '%s\\n' {} > {}", q(p), q(place_file)),
        None => format!("rm {}", q(place_file)),
    };
    Ok(format!(
        "Rollback (with arcaded stopped), back to the original folder exactly as it was:\n  {back}\n  rm -rf {} {} {} {} {} {}\nOnce the new file is good, free the original's space:\n  rm -rf {}",
        q(final_path),
        q(&ddir.join("chain.mdbx.rollback.txt")),
        q(&lck_of(final_path)),
        q(&ddir.join(crate::ixset::DIR)),
        q(&ddir.join(crate::jfiles::DIR)),
        q(bodies),
        q(cdir)
    ))
}

/// Free bytes on the drive of `p` (None: not known).
#[cfg(unix)]
fn free_bytes(p: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(windows)]
fn free_bytes(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total) = (0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(any(unix, windows)))]
fn free_bytes(_: &Path) -> Option<u64> {
    None
}
