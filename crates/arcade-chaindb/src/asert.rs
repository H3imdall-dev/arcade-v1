//! The absolute ASERT difficulty rule ([`ChainParams::asert`]) over stored headers: finding the
//! anchor block on a header's own branch, and checking again the headers stored before this
//! arcade knew the rule.

use crate::db::{ChainDb, HeaderRec, STATUS_INVALID, UNDO_DEPTH};
use crate::schema::{k_height, HDR};
use arcade_chain::asert::Anchor;
use arcade_chain::params::{check_asert, ChainParams};
use arcade_chain::{Hash256, Header};
use arcade_store::{Result, StoreError};
use std::cell::Cell;
use std::collections::HashMap;

/// STATE: the height up to which the stored headers were checked against the rule.
const CHECKED: &str = "asert_checked";

/// The last header an anchor was looked up for, and that anchor. The next header is nearly always
/// built on that one, so its lookup ends after a step.
pub(crate) type LastAnchor = Cell<Option<(Hash256, Anchor)>>;

impl ChainDb {
    /// The anchor for a header built on `parent` (at the anchor's height or above), on that
    /// header's own branch: walked down from `parent` through `pending` (headers not stored yet)
    /// and the store, straight to the anchor once the walk meets the connected chain.
    pub(crate) fn asert_anchor(&self, params: &ChainParams, pending: &HashMap<Hash256, HeaderRec>, parent: Hash256, last: &LastAnchor) -> Result<Option<Anchor>> {
        let Some(rule) = params.asert else { return Ok(None) };
        let (c, at) = (params.chain_no, rule.anchor_height());
        let get = |h: &Hash256| -> Result<HeaderRec> {
            match pending.get(h) {
                Some(r) => Ok(r.clone()),
                None => self.header(c, h)?.ok_or_else(|| StoreError::Other(format!("header {h} is missing under a stored one"))),
            }
        };
        let mut h = parent;
        let anchor = loop {
            if let Some((_, a)) = last.get().filter(|l| l.0 == h) {
                break a;
            }
            let rec = get(&h)?;
            if rec.height <= at {
                if rec.height < at {
                    return Ok(None);
                }
                break Anchor { bits: rec.header.bits, parent_time: get(&rec.header.prev)?.header.time };
            }
            h = match self.hash_at(c, at)? {
                Some(a) if !pending.contains_key(&h) && self.hash_at(c, rec.height)? == Some(h) => a,
                _ => rec.header.prev,
            };
        };
        last.set(Some((parent, anchor)));
        Ok(Some(anchor))
    }

    /// Check the stored headers against the rule: an arcade updated after the rule's height may
    /// hold a branch that breaks it. The first header of such a branch is marked invalid with all
    /// built on it ([`ChainDb::mark_invalid`]), so the next round follows the best chain left and
    /// takes the branch's blocks back as in any reorg (as deep as the undo window; past it the
    /// sync says so and the chain has to be installed again). Returns the ids marked. How far the
    /// check came is kept: the next one starts an undo window under it.
    pub(crate) fn asert_recheck(&self, params: &ChainParams) -> Result<Vec<Hash256>> {
        let c = params.chain_no;
        let mut marked = Vec::new();
        let Some(rule) = params.asert else { return Ok(marked) };
        let done: u32 = self.state_text(c, CHECKED)?.and_then(|s| s.parse().ok()).unwrap_or(0);
        let mut height = rule.from.max(done.saturating_sub(UNDO_DEPTH));
        let (none, last) = (HashMap::new(), LastAnchor::default());
        loop {
            let rows = self.store(c).read(|r| r.scan_prefix(HDR, &k_height(c, height)))?;
            if rows.is_empty() {
                break;
            }
            for (_, d) in rows {
                let header = Header::parse(d[..80].try_into().unwrap());
                let id = params.block_id(&header);
                // (Marked with its parent, or before.)
                if self.header(c, &id)?.is_none_or(|r| r.status == STATUS_INVALID) {
                    continue;
                }
                let Some(parent) = self.header(c, &header.prev)? else { continue };
                let anchor = self.asert_anchor(params, &none, header.prev, &last)?;
                if let Err(why) = check_asert(params, &header, height, &parent.header, anchor) {
                    eprintln!("{}: stored header {id} at height {height}: {why}; marked invalid, back to the best valid chain", params.key);
                    self.mark_invalid(params, &id, None)?;
                    marked.push(id);
                }
            }
            height += 1;
        }
        if height > rule.from && height - 1 != done {
            self.set_state_text(c, CHECKED, Some(&(height - 1).to_string()))?;
        }
        Ok(marked)
    }
}
