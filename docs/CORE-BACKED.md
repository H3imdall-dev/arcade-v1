# Core-backed chains: use the Core an operator already runs

Someone who already runs a coin's Core shouldn't have to download that chain again, or keep a second plain copy of
it, to run an arcade and seal it. Plan: issue 238 on @strawberry/arcade-v1. Part 1 is built (below); parts 2–4 wait
for review.

## Part 1: follow the Core already running (built)

`crates/arcaded/src/localcore.rs`. The arcade connects to the operator's Core on this computer **as a P2P peer**
(127.0.0.1 and the chain's P2P port, or the `port=` / `bind=` in the Core's conf file) and takes the
chain's headers and blocks from it, while the Core keeps running.

- **Nothing new to set up in the Core.** It needs no RPC password, no cookie access and no upgrade: every Core
  version speaks P2P, and listens by default. A conf with `listen=0` is refused with a message saying so.
- **The conf file** is the coin's own (`dogecoin.conf`) when there is one, else the `.conf` files in the folder. As in
  Core, the first value counts, and the network's own section (`[main]`, `[test]`, `[testnet4]`) comes before the
  top part. When nothing that can serve answers there, 127.0.0.1 and the chain's usual port are tried.
- **It must show that it can serve** before it is kept: it keeps every block (not pruned), it sends this chain's first
  block (several coins share one network magic, so a handshake alone would take another coin's Core), and it answers
  with headers (a Core in its first sync doesn't). Its address must be on this computer or its private network.
- **Checked as from any peer.** Proof of work (AuxPoW too), merkle roots, the chain's rules. A Core that is wrong or
  lies can't make the arcade take a bad block.
- **`only` (the default):** that Core is the chain's only coin peer, and no arcade on the mesh is asked for the
  chain's blocks (`Node::block_offers` is empty; the home chain's mesh bootstrap is off too), so nothing is
  downloaded from the internet. Transactions this arcade sends on that chain go to the Core, which relays them. If the
  Core stops, the chain waits and says "waiting for your … Core at …: it doesn't answer", with the command that lets
  it use the network too. If the Core is over 1,000 blocks behind the arcade, the chain says how many and asks again
  every 25 seconds.
  - A block body lost here (its sealed copy gone) is asked from the Core first, and from arcades only when the Core
    can't send it.
  - `chains.refill` needs one source by default there, not two: there is no second one to ask.
- **Not `only`:** the Core comes first while it keeps up, then the usual peers and arcades. If it stalls or is far
  behind, it rests as any peer does, and is first again once it has sent new blocks.
- The Core's address is not sent to other arcades with the coin peers, and its folder is not in `chains.status`.

How it's set:
- **At install:** `chains.add` with `core_dir` (the installer's "Do you already run … Core on this computer?").
  - Core stopped: its folder is read in place at once (`chains.copy_from_dir`, as before), and afterwards that Core
    is kept as the first peer (not `only`), for when it runs again.
  - Core running: the chain follows it (`only`) when it can serve. When it can't, the install downloads from the
    network and the event log says why.
- **Any time, on an installed chain:** `chains.local_core {key, addr? | dir?, only?, off?}`. The Core must show that
  it can serve first. `only: false` alone on a Core already set changes just that and doesn't ask the Core, so it works
  while the Core is off. `chains.status` shows it as `local_core` and on the Source row.
- **Forgotten** with `off: true`, when the chain is removed, and when it is added again.

Kept in arcade.mdbx META `chains_local_core` as {net: {addr, only, dir?, since}}. It is read on each peer search.
A change makes the chain thread let its present source go and search again within seconds; until it has, `local_core`
says `in_force: false` and "from the next connection".

What part 1 doesn't change: the arcade still stores its own copy of the blocks (`chain.mdbx.bodies`) and, with
Earn ARCADE on, seals and then deletes them as now. Part 2 removes that copy.

## Parts 2–4 (not built)

2. `bodies: core`: no plain copy of the blocks in the arcade. A block's bytes are read from the Core when they're
   needed, checked against the arcade's own header, and sealed straight from there.
3. A per-chain cap on how much to seal.
4. Optional: retire the Core into the arcade, which answers Core's RPC from its sealed copy.

The sealed copy itself can't be the Core's copy. Each arcade's sealed copy is encoded with its own key, so an audit
proves that this arcade holds its own copy. If plain blocks that anyone can read could answer audits, one Core
could back any number of earning arcades.
