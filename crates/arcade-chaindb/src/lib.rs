//! `chain.mdbx`: each chain stored once, exactly as on the wire, with its indexes
//! (txid, coins, spends, address coins and history, undo) updated in the same commit
//! as the block. See docs/PLAN.md §4-5.

pub mod ablastate;
pub mod addrbuild;
mod asert;
pub(crate) mod coinset;
pub mod cheaprun;
pub mod coinwatch;
pub mod coreimport;
pub mod cpushare;
pub mod copyout;
pub mod db;
pub mod indexer;
pub mod initsync;
pub mod ixconv;
pub mod ixdirect;
pub mod ixfile;
pub mod ixord;
pub mod initpass;
pub mod initprog;
pub mod initjoin;
pub mod ixbulk;
pub mod ixinit;
pub(crate) mod ixvalues;
pub mod ixset;
pub mod pace;
pub mod jfiles;
pub mod journal;
pub mod rules;
mod powagain;
pub mod proven;
pub mod schema;
pub mod split;
pub mod stake;
pub mod mwebpass;
pub mod sync;
pub mod txcheck;
pub mod txruns;
pub mod undo;

pub use db::{ChainDb, Coin, HeaderRec, RichList, RichRow, Tip};
pub use proven::MoneyDepth;
pub use indexer::{BlockCtx, Bulk, Indexer, Prevout, SparseCtx};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod coreimport_tests;
#[cfg(test)]
mod stake_tests;
#[cfg(test)]
mod mwebpass_tests;
#[cfg(test)]
mod initsync_tests;
