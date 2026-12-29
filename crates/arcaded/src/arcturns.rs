//! The turns this arcade's key has used (docs/ARCADECHAIN.md §14.22): a writer has one block on a parent (§5.1), and
//! two signed ones prove cheating, whenever and by whoever they are shown: the key loses its replicas, its pay and its
//! weight for good. So the parents written on are kept on disk, and saved before a block leaves this computer.
//!
//! What is on disk can be older than what the key has done: a folder put back from a backup, or a key that ran
//! elsewhere meanwhile. An arcade whose folder wasn't in use in the last [`GAP_SECS`] can't tell that from having been
//! switched off, so its writer waits first ([`Turns::holds`]): for a block made since it started, which the key can't
//! have written on, or until it is as far as the arcades it is linked to and [`HOLD`] has passed. A block of its own on
//! the tip would be the tip there, so none of them has one. A quick restart waits for nothing.

use arcade_chain::hash::Hash256;
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Parents the writer remembers having written on.
const WROTE_KEEP: usize = 1_000;
/// A folder in use this lately knows every turn its key has used.
const GAP_SECS: u64 = 600;
/// How long the writer waits after a longer gap, when no new block comes.
const HOLD: Duration = Duration::from_secs(600);
/// How often the folder is marked as in use.
const MARK_EVERY: Duration = Duration::from_secs(60);

const WROTE: &str = "wrote";
/// The block written on each parent, by the parent (crate::arcsvc `save_written`).
pub const BLOCKS: &str = "wrote-blocks";
const IN_USE: &str = "writer-seen";

pub struct Turns {
    dir: PathBuf,
    wrote: VecDeque<Hash256>,
    started: u64,
    began: Instant,
    holding: bool,
    marked: Option<Instant>,
    /// A turn marked since the last save.
    unsaved: bool,
    /// Turns whose block was given up: it stays here, also when its file couldn't be deleted.
    given_up: HashSet<Hash256>,
}

impl Turns {
    /// As `dir` (the chain's folder) has them, at `now` (seconds since 1970). `tip_time`: of the newest block stored
    /// here, None for block 0; it stands in for the mark of a folder from before there was one.
    pub fn open(dir: &Path, now: u64, tip_time: Option<u64>) -> Turns {
        let wrote = std::fs::read_to_string(dir.join(WROTE)).unwrap_or_default().lines().filter_map(|l| Hash256::from_hex(l.trim()).ok()).collect();
        let seen = std::fs::read_to_string(dir.join(IN_USE)).ok().and_then(|t| t.trim().parse().ok()).or(tip_time).unwrap_or(0);
        Turns { dir: dir.to_path_buf(), wrote, started: now, began: Instant::now(), holding: now.saturating_sub(seen) > GAP_SECS, marked: None, unsaved: false, given_up: HashSet::new() }
    }

    pub fn used(&self, parent: &Hash256) -> bool {
        self.wrote.contains(parent)
    }

    /// The turn on `parent` is used, here at once; on disk with the next [`Turns::keep`].
    pub fn mark(&mut self, parent: Hash256) {
        self.wrote.push_back(parent);
        self.unsaved = true;
    }

    /// What is marked, on the disk when this returns: that can take seconds on a busy one, so never under the chain's
    /// lock. False when it couldn't be saved.
    pub fn keep(&mut self) -> bool {
        if !std::mem::take(&mut self.unsaved) {
            return true;
        }
        while self.wrote.len() > WROTE_KEEP {
            if let Some(old) = self.wrote.pop_front() {
                let _ = std::fs::remove_file(self.dir.join(BLOCKS).join(old.to_hex()));
            }
        }
        let text: String = self.wrote.iter().map(|h| h.to_hex() + "\n").collect();
        let saved = self.save(WROTE, &text);
        if let Err(e) = &saved {
            eprintln!("arc: couldn't keep the parents this arcade wrote on: {e}");
        }
        saved.is_ok()
    }

    /// [`Turns::mark`] and [`Turns::keep`], for a block of this arcade's own. False when that couldn't be saved: the
    /// block on it must not leave this computer, or after a restart the turn would look free again.
    pub fn remember(&mut self, parent: Hash256) -> bool {
        self.mark(parent);
        let kept = self.keep();
        if !kept {
            eprintln!("arc: the block this arcade wrote on {} stays here", &parent.to_hex()[..16]);
            // Not offered again later either.
            self.drop_block(&parent);
        }
        kept
    }

    /// The block written on `parent` isn't offered again; its turn stays used.
    pub fn drop_block(&mut self, parent: &Hash256) {
        self.given_up.insert(*parent);
        let _ = std::fs::remove_file(self.dir.join(BLOCKS).join(parent.to_hex()));
    }

    /// The block written on `parent`, to be offered again: none for one that was given up.
    pub fn block_on(&self, parent: &Hash256) -> Option<Vec<u8>> {
        if !self.used(parent) || self.given_up.contains(parent) {
            return None;
        }
        std::fs::read(self.dir.join(BLOCKS).join(parent.to_hex())).ok()
    }

    /// Whether the writer still waits, not sure that its key's turn on the tip (`height`, `time`) is free. `sure`: this
    /// copy is as far as the arcades it hears (asked only once [`HOLD`] has passed). Block 0 is anybody's to write on
    /// at a chain's start, but not for a key that has written: its copy is only being fetched again.
    pub fn holds(&mut self, now: u64, (height, time): (u64, u64), sure: impl FnOnce() -> bool) -> bool {
        if self.holding {
            if height == 0 && self.wrote.is_empty() {
                return false;
            }
            if !(time >= self.started || self.began.elapsed() >= HOLD && sure()) {
                return true;
            }
            self.holding = false;
        }
        // Marked only from here on: a restart during the wait waits again.
        if self.marked.is_none_or(|t| t.elapsed() >= MARK_EVERY) {
            self.marked = Some(Instant::now());
            // (Not flushed, as this runs under the chain's lock. The turns themselves are.)
            let _ = std::fs::write(self.dir.join(IN_USE), now.to_string());
        }
        false
    }

    /// Whole or not at all, and on the disk when this returns.
    fn save(&self, name: &str, text: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let (file, tmp) = (self.dir.join(name), self.dir.join(format!("{name}.new")));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &file)?;
        // The rename too, where a folder can be flushed (not on Windows).
        let _ = std::fs::File::open(&self.dir).and_then(|d| d.sync_all());
        Ok(())
    }
}

/// Delete the chain's folder but for the turns: the chain taken off and added again, its key has still used them. The
/// mark goes: the copy starts from block 0, on parents older than the turns kept here, so its writer waits
/// ([`Turns::holds`]) however soon it is added again.
pub fn clear_folder(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        // (With the new list, which the writer may be saving right now.)
        if [WROTE, "wrote.new", BLOCKS].iter().any(|k| e.file_name() == *k) {
            continue;
        }
        if e.file_type()?.is_dir() { std::fs::remove_dir_all(e.path())? } else { std::fs::remove_file(e.path())? }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    /// A quick restart writes at once; a folder that wasn't in use waits for a block newer than the start, or until it
    /// is sure after a while; the start of a chain waits for nothing.
    #[test]
    fn a_folder_not_in_use_lately_waits_before_it_writes() {
        let dir = tempfile::tempdir().unwrap();
        let no = || -> bool { panic!("not asked yet") };
        // In use a moment ago, by its mark or (before there were marks) by its newest block.
        assert!(!Turns::open(dir.path(), NOW, Some(NOW - 300)).holds(NOW, (9, NOW - 300), no));
        assert!(!Turns::open(dir.path(), NOW + 400, Some(5)).holds(NOW + 400, (9, 5), no), "marked at the call before");
        // Not in use for longer: put back from a backup, or only switched off.
        let later = NOW + 100_000;
        let mut t = Turns::open(dir.path(), later, Some(later - 1));
        assert!(!t.holds(later, (0, 5), no), "block 0");
        assert!(t.holds(later, (9, later - 5), no) && t.holds(later, (9, later - 1), no));
        assert!(Turns::open(dir.path(), later + 60, None).holds(later + 60, (9, later), no), "a restart meanwhile waits again");
        assert!(!t.holds(later, (10, later), no), "made since the start");
        assert!(!t.holds(later, (9, later - 5), no), "and then it is over");
        assert!(!Turns::open(dir.path(), later + 60, None).holds(later + 60, (10, later - 5), no));
        // No new block: after the wait, once it is sure.
        let mut t = Turns::open(dir.path(), later + 100_000, None);
        t.began = Instant::now().checked_sub(HOLD).unwrap();
        assert!(t.holds(later, (9, 5), || false));
        assert!(!t.holds(later, (9, 5), || true));
    }

    /// The turns are kept over a restart and over the chain taken off; one that couldn't be saved says so.
    #[test]
    fn used_turns_are_kept() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("arctest");
        let (a, b) = (Hash256([1; 32]), Hash256([2; 32]));
        let mut t = Turns::open(&dir, NOW, None);
        assert!(!t.used(&a) && t.remember(a) && t.used(&a));
        std::fs::create_dir_all(dir.join(BLOCKS)).unwrap();
        std::fs::write(dir.join(BLOCKS).join(a.to_hex()), b"x").unwrap();
        std::fs::create_dir_all(dir.join("replicas/one")).unwrap();
        std::fs::write(dir.join("left-behind"), b"x").unwrap();
        std::fs::write(dir.join(IN_USE), NOW.to_string()).unwrap();
        clear_folder(&dir).unwrap();
        assert!(!dir.join("replicas").exists() && !dir.join("left-behind").exists());
        assert!(dir.join(BLOCKS).join(a.to_hex()).exists());
        // Added again at once: it waits from block 0 on, until it is as far as the others.
        let mut t = Turns::open(&dir, NOW, None);
        assert!(t.used(&a) && !t.used(&b));
        assert!(t.holds(NOW, (0, 5), || true) && t.holds(NOW, (700, NOW - 9_000), || true));
        t.began = Instant::now().checked_sub(HOLD).unwrap();
        assert!(t.holds(NOW, (700, NOW - 9_000), || false) && !t.holds(NOW, (900, NOW - 60), || true));
        // One that others showed is used at once, and on disk with the next save.
        let c = Hash256([3; 32]);
        t.mark(c);
        assert!(t.used(&c) && !Turns::open(&dir, NOW, None).used(&c));
        assert!(t.keep() && Turns::open(&dir, NOW, None).used(&c) && t.keep());
        // One whose turn can't be saved is given up, also when its file is still there.
        let d = Hash256([4; 32]);
        let file = dir.join(BLOCKS).join(d.to_hex());
        assert_eq!(t.block_on(&a), Some(b"x".to_vec()));
        std::fs::remove_file(dir.join(WROTE)).unwrap();
        std::fs::create_dir_all(dir.join(WROTE).join("in the way")).unwrap();
        assert!(!t.remember(d));
        std::fs::write(&file, b"x").unwrap();
        assert!(t.used(&d) && t.block_on(&d).is_none() && t.block_on(&a).is_some());
        // Nowhere to save it.
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, b"a file where the folder was").unwrap();
        assert!(!t.remember(b) && t.used(&b));
    }
}
