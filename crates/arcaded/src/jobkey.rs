//! Whose keys a job that runs for hours signs with.
//!
//! A job (a long inscription, its refund) is started by one account under one path scheme, and the account in use can
//! change before it is over. What it signs later must come from the key it started with: its locks name that key, and
//! its pieces are joined by their sender. Newer jobs write their account down (`account`); older ones name no account,
//! but their transactions name the key. Either way the key is looked for among the accounts on this arcade, in both
//! path schemes and every address kind, and when none of them has it nothing is signed and the job stays as it is.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_wallet::secp256k1::{PublicKey, SECP256K1};
use arcade_wallet::SecretKey;

/// The account here with a key on `p` that `holds` says is the one, and that key. The job's own account (`first`) is
/// looked at first, then the one in use, then the others.
pub fn find(node: &Node, p: &ChainParams, first: Option<&str>, holds: impl Fn(&SecretKey) -> bool) -> Option<(String, SecretKey)> {
    let mut ids: Vec<String> = first.map(String::from).into_iter().collect();
    ids.push(node.app.active_account());
    ids.push(String::new());
    ids.extend(crate::accountsvc::ids(node));
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids.into_iter().find_map(|id| {
        let k = node.app.account_every_key(&id, p).ok()?.into_iter().find(|k| holds(k))?;
        Some((id, k))
    })
}

/// [`find`] by the public key (compressed).
pub fn find_pub(node: &Node, p: &ChainParams, first: Option<&str>, want: &[u8]) -> Option<(String, SecretKey)> {
    find(node, p, first, |k| PublicKey::from_secret_key(SECP256K1, k).serialize()[..] == *want)
}

/// What a job says when no account here has its key.
pub fn missing(first: Option<&str>) -> String {
    let who = match first {
        Some(id) if !id.is_empty() => format!("account {id}"),
        _ => "an account".to_string(),
    };
    format!("this was started with the key of {who} that is not on this arcade now (signed out?): nothing was signed, and it stays here until that account is added back with its words")
}
