#!/usr/bin/env python3
"""A DigiDollar mint and redeem built by arcade_wallet::ddmint (examples/ddmint_regtest.rs), sent to a real DigiByte
Core 9.26.x on regtest (-digidollar=1, mock oracle): Core's own consensus takes them or says why not.

    ddmint_regtest.py <digibyte bin dir> <ddmint_regtest example binary>

A $100 mint at tier 0 (240 blocks) at $0.0065 a DGB, then its redeem once the lock passes: the supply goes to $100
and back to $0, and the vault's DGB comes back whole."""
import json, os, secrets, shutil, subprocess, sys, tempfile, time

BIN, EX = sys.argv[1], sys.argv[2]
D = tempfile.mkdtemp(prefix="ddmint-regtest-")
ARGS = [f"-datadir={D}", "-regtest", "-rpcuser=u", "-rpcpassword=p", "-rpcport=19443"]


def cli(*a):
    out = subprocess.run([f"{BIN}/digibyte-cli", *ARGS, *map(str, a)], capture_output=True, text=True)
    if out.returncode:
        raise RuntimeError(f"{a[0]}: {out.stderr.strip()}")
    s = out.stdout.strip()
    try:
        return json.loads(s)
    except json.JSONDecodeError:
        return s


def ex(mode, req):
    r = json.loads(subprocess.run([EX, mode], input=json.dumps(req), capture_output=True, text=True, check=True).stdout)
    if "error" in r:
        raise RuntimeError(f"{mode}: {r['error']}")
    return r


def stats():
    s = cli("getdigidollarstats")
    return {k: s.get(k) for k in ("total_dd_supply", "total_collateral", "active_positions", "health_percentage", "system_health") if k in s} or s


subprocess.run([f"{BIN}/digibyted", *ARGS, "-digidollar=1", "-txindex=1", "-listen=0", "-port=19444", "-daemon"], check=True)
try:
    for _ in range(60):
        try:
            cli("getblockcount")
            break
        except RuntimeError:
            time.sleep(1)
    key = secrets.token_hex(32)
    k = ex("keys", {"key": key})
    addr = cli("decodescript", k["p2pkh"])["address"]
    cli("generatetoaddress", 700, addr)
    cli("setmockoracleprice", 6500)
    cli("generatetoaddress", 2, addr)
    print("before:", json.dumps(stats()))

    def coins():
        tip = cli("getblockcount")
        got = cli("scantxoutset", "start", json.dumps([f"addr({addr})"]))["unspents"]
        return tip, [{"txid": u["txid"], "vout": u["vout"], "value": round(u["amount"] * 1e8), "script": u["scriptPubKey"]}
                     for u in got if u["height"] <= tip - 100]

    tip, utxos = coins()
    cents, tier, price = 10_000, 0, 6500
    least = -(-cents * 100_000_000 * 1000 * 100 // price)     # tier 0: 1000%, health 30,000 (nothing minted yet)
    collateral = least + least * 3 // 100
    m = ex("mint", {"key": key, "utxos": utxos, "cents": cents, "tier": tier, "tip": tip, "collateral": collateral})
    txid = cli("sendrawtransaction", m["hex"])
    assert txid == m["txid"], (txid, m["txid"])
    cli("generatetoaddress", 1, addr)
    print(f"MINT accepted: {txid} in block {cli('getblockcount')}, locks {collateral / 1e8:,.8f} DGB until {m['lock_height']}, fee {m['fee'] / 1e8}")
    print("after mint:", json.dumps(stats()))

    # Past the lock (tier 0: 240 blocks + the 100-block buffer), then the redeem.
    cli("generatetoaddress", m["lock_height"] - cli("getblockcount"), addr)
    cli("setmockoracleprice", 6500)
    cli("generatetoaddress", 1, addr)
    _, utxos = coins()
    fee = [u for u in utxos if u["txid"] != txid][:1]
    r = ex("redeem", {"key": key, "vault": {"txid": txid, "vout": 0, "value": collateral, "cents": cents, "lock": m["lock_height"]},
                      "held": [{"txid": txid, "vout": 1, "cents": cents}], "fees": fee, "pay": k["p2pkh"], "burn": cents})
    rid = cli("sendrawtransaction", r["hex"])
    cli("generatetoaddress", 1, addr)
    back = cli("getrawtransaction", rid, "true")
    assert back["confirmations"] == 1
    assert round(back["vout"][0]["value"] * 1e8) == collateral, "every DGB the vault locked"
    assert back["vout"][0]["scriptPubKey"]["address"] == addr
    print(f"REDEEM accepted: {rid}, {collateral / 1e8:,.8f} DGB back to {addr}, burned ${r['burned'] / 100:.2f}, fee {r['fee'] / 1e8}")
    print("after redeem:", json.dumps(stats()))
    print("OK")
finally:
    try:
        cli("stop")
        time.sleep(3)
    except RuntimeError:
        pass
    shutil.rmtree(D, ignore_errors=True)
