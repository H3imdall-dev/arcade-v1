//! Readahead for a long pass over most of a file (docs/INITSYNC.md, "Block passes read ahead").
//!
//! libmdbx turns the kernel's readahead off for its whole memory map (`MADV_RANDOM`) once the
//! file is bigger than the free memory: right for lookups, which want one page each. A pass that
//! reads every stored block (the init build's pass, the address build's and index build's
//! extracts) then faults the file in one 4 KiB page at a time, and on a hard disk each of those
//! is a wait for the platter: a Dogecoin pass read 4.4 MB/s at 96% busy. While a pass runs, the
//! map is set to sequential reads instead (the kernel reads ahead of each fault, in large reads,
//! and drops what was read soon), and set back to random reads when the last pass on that file
//! ends. A file libmdbx reads ahead anyway (smaller than memory) is left alone.
//!
//! Only the kernel's hint changes: what is read, and every row a pass writes, is the same.
//! Linux only; elsewhere it does nothing.

use crate::Store;
use std::collections::HashMap;
use std::sync::Mutex;

/// Passes running per open database, and the parts of its map they set to sequential reads.
static OPEN: Mutex<Option<HashMap<usize, (usize, Vec<(usize, usize)>)>>> = Mutex::new(None);

/// While held, the store's memory map reads ahead (see the module notes).
pub struct Streaming {
    id: usize,
}

impl Drop for Streaming {
    fn drop(&mut self) {
        let mut m = OPEN.lock().unwrap();
        let Some(map) = m.as_mut() else { return };
        let Some((n, _)) = map.get_mut(&self.id) else { return };
        *n -= 1;
        if *n == 0 {
            let (_, parts) = map.remove(&self.id).unwrap();
            for (at, len) in parts {
                advise(at, len, Advice::Random);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Advice {
    Random,
    Sequential,
}

#[cfg(target_os = "linux")]
fn advise(at: usize, len: usize, a: Advice) {
    let flag = match a {
        Advice::Random => libc::MADV_RANDOM,
        Advice::Sequential => libc::MADV_SEQUENTIAL,
    };
    // Only a hint about the map's pages: nothing is read or written through the pointer, and a
    // range no longer mapped gives an error that changes nothing.
    unsafe {
        libc::madvise(at as *mut libc::c_void, len, flag);
    }
}

#[cfg(not(target_os = "linux"))]
fn advise(_at: usize, _len: usize, _a: Advice) {}

/// The parts of this process's map of `path` (start, length), and whether each reads at random.
#[cfg(target_os = "linux")]
fn parts_of(path: &std::path::Path) -> Vec<(usize, usize, bool)> {
    let Ok(text) = std::fs::read_to_string("/proc/self/smaps") else { return Vec::new() };
    let want = path.to_string_lossy();
    let mut out = Vec::new();
    let mut cur: Option<(usize, usize)> = None;
    for line in text.lines() {
        if let Some(flags) = line.strip_prefix("VmFlags:") {
            if let Some((at, len)) = cur.take() {
                out.push((at, len, flags.split_whitespace().any(|f| f == "rr")));
            }
            continue;
        }
        // A mapping's first line: "start-end perms offset dev inode path".
        let mut f = line.split_whitespace();
        let Some(range) = f.next() else { continue };
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) else { continue };
        let name = f.nth(4).unwrap_or("");
        cur = (name == want && b > a).then_some((a, b - a));
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn parts_of(_path: &std::path::Path) -> Vec<(usize, usize, bool)> {
    Vec::new()
}

impl Store {
    /// Read ahead in this file's map while the returned guard is held (see the module notes).
    pub fn streaming(&self) -> Streaming {
        let mut m = OPEN.lock().unwrap();
        let map = m.get_or_insert_with(HashMap::new);
        let e = map.entry(self.id).or_insert((0, Vec::new()));
        if e.0 == 0 {
            e.1 = parts_of(&self.path).into_iter().filter(|p| p.2).map(|(at, len, _)| (at, len)).collect();
            for (at, len) in &e.1 {
                advise(*at, *len, Advice::Sequential);
            }
        }
        e.0 += 1;
        Streaming { id: self.id }
    }

    /// Whether any part of this file's map reads at random (libmdbx's setting for a file bigger
    /// than the free memory). False where that can't be seen (not Linux).
    pub fn reads_at_random(&self) -> bool {
        parts_of(&self.path).iter().any(|p| p.2)
    }

    /// Set the whole map to random reads, as libmdbx does for a file bigger than the free
    /// memory: for tests and benchmarks of a big file's reads on a small one.
    #[doc(hidden)]
    pub fn read_at_random_as_if_big(&self) {
        for (at, len, _) in parts_of(&self.path) {
            advise(at, len, Advice::Random);
        }
    }
}
