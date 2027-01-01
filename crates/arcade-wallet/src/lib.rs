pub mod cashtok;
pub mod dd;
pub mod ddtrade;
pub mod ddlock;
pub mod ddmint;
pub mod descriptor;
pub mod htlc;
pub mod ordwrite;
pub mod ordtap;
pub mod oldtables;
pub mod keys;
pub mod legacy;
pub mod legs;
pub mod multisig;
pub mod mweb;
pub mod mwebtx;
pub mod psbt;
pub mod slots;
pub mod taproot;
pub mod tx;
pub mod verify;

pub use arcade_chain::params::{ChainParams, PEPECOIN_TEST};
/// Every chain's parameters (callers that derive keys for a chain by its key).
pub use arcade_chain::params as chains;
pub use secp256k1;
pub use secp256k1::SecretKey;
