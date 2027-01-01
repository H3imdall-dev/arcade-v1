#!/usr/bin/env python3
"""Bitcoin Cash on ARCADE (rules version 15), with real testnet4 blocks on a closed local ARCADE chain. A writes the ARCADE
chain and installs Bitcoin Cash testnet4 from its own nodes; then the network is taken away, so B can only install it
from A, and C, which never installs it, can only borrow it from A or B. Checks:

1. below version 15's height the chain isn't paid (the Earn switch says so), and from it A and B seal it;
2. its blocks and coins segments are listed (B makes the same roots as A and stands behind them), B's sealed copies
   register and B is paid;
3. C reads a block, a transaction and an address of it, with the answers A gives.

Run: python3 bchnet.py ARCADED WORKDIR, in a container or namespace of its own with a way out at first; when it prints
"TAKE THE NETWORK AWAY", do so (docker network disconnect NET CONTAINER).
"""
import hashlib, json, os, shutil, socket, subprocess, sys, time

EXE, WORK = sys.argv[1], sys.argv[2]
PORTS = {"A": (18921, 18931), "B": (18922, 18932), "C": (18923, 18933)}
procs = {}
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def b58decode(s):
    n = 0
    for ch in s:
        n = n * 58 + B58.index(ch)
    raw = n.to_bytes(25, "big")
    return raw[1:21]


def b58check(ver, payload):
    raw = bytes([ver]) + payload
    raw += hashlib.sha256(hashlib.sha256(raw).digest()).digest()[:4]
    n, out = int.from_bytes(raw, "big"), ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    return "1" * (len(raw) - len(raw.lstrip(b"\0"))) + out


def home(n):
    return os.path.join(WORK, n)


CLAIM_BY = {}


def call(n, cmd, **p):
    p["cmd"] = cmd
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(60)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps(p) + "\n").encode())
    r = json.loads(s.makefile().readline())
    s.close()
    # A new wallet's addresses go on the chain before its first @handle: the claim waits for their block.
    if cmd == "tag.claim" and str(r.get("error")).startswith("proofs_wait") and time.time() < CLAIM_BY.setdefault(n, time.time() + 180):
        time.sleep(3)
        return call(n, **p)
    if not r.get("ok"):
        raise RuntimeError(f"{n} {cmd}: {r.get('error')}")
    return r["result"]


def start(n, peer=None, settings=None, env=None):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds"]
    if peer:
        args += ["--mesh-peer", f"127.0.0.1:{PORTS[peer][1]}"]
    if settings:
        args += ["--arc-local", settings]
    log = open(os.path.join(WORK, f"{n}.log"), "a")
    procs[n] = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, **(env or {})))
    for _ in range(600):
        try:
            call(n, "status")
            return
        except Exception:
            time.sleep(0.2)
    raise RuntimeError(f"{n} didn't start")


def stop(n):
    p = procs.pop(n)
    p.terminate()
    try:
        p.wait(60)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()


def wait(what, cond, secs, show=None):
    t, last = time.time(), 0
    while time.time() - t < secs:
        try:
            if cond():
                return True
        except Exception as e:
            print("   ", what, ":", e)
        if show and time.time() - last > 30:
            last = time.time()
            print("   ", show())
        time.sleep(2)
    print(f"  timed out: {what}")
    return False



KEY, FROM = "bchtest", 400
fails = []


def check(name, ok, extra=""):
    print(("  ok   " if ok else "  FAIL ") + name, extra, flush=True)
    if not ok:
        fails.append(name)


def online():
    try:
        socket.create_connection(("1.1.1.1", 443), 3).close()
        return True
    except OSError:
        return False


def synced(n):
    r = call(n, "chains.status", key=KEY)
    # With the coin's own network out of reach the state says so; then the height tells: as high as A.
    return str(r.get("state", "")).startswith("synced") or (n != "A" and r.get("tip") is not None and r["tip"] == call("A", "chains.status", key=KEY)["tip"])


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    pays = {}
    for n in "AB":
        start(n)
        ident = call(n, "status")["node_id"]
        if n == "A":
            ida = ident
        call(n, "wallet.create")
        pays[n] = b58check(0x53, b58decode(call(n, "start.status")["address"]))
        stop(n)
    settings = {
        "net": "arctest",
        "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32, "beacon_2": "04" * 32, "difficulty": "1099511627776"},
        "holders": [{"key": ida, "bytes": 1 << 30, "pay": pays["A"]}],
        "steps_per_second": 1_000_000,
        "block_seconds": 2,
        "audit_period": 120,
        "rules": [[14, 0], [15, FROM]],
    }
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    h = lambda n: call(n, "arc.status")["height"]
    seal = lambda n: call(n, "arc.sealing", chain=KEY)
    st = lambda n: str(call(n, "chains.status", key=KEY).get("state", ""))[:110]

    print("1. A installs Bitcoin Cash testnet4 from its own nodes, before the ARCADE chain starts", flush=True)
    start("A", settings=sp)
    call("A", "chains.add", key=KEY, mode="full", **{"with": ["addresses", "cashtokens"]})
    check("A has the chain", wait("A synced", lambda: synced("A"), 3000, show=lambda: st("A")), st("A"))
    print("TAKE THE NETWORK AWAY", flush=True)
    check("no way out any more", wait("offline", lambda: not online(), 900))

    print("2. The ARCADE chain starts; below version 15 the chain isn't paid", flush=True)
    call("A", "chains.add", key="arctest")
    wait("A writes", lambda: h("A") >= 5, 300)
    try:
        call("A", "arc.earn", chain=KEY, on=True)
        early = "switched on"
    except RuntimeError as e:
        early = str(e)
    check("Earn refused below version 15", h("A") < FROM and "not paid" in early, f"at {h('A')}: {early}")

    print("3. B installs it with A as the only source", flush=True)
    start("B", peer="A", settings=sp)
    call("B", "chains.add", key="arctest")
    t = time.time()
    # A plain install: init wants several sources to agree on the headers first, and here there is one.
    call("B", "chains.add", key=KEY, mode="full", init=False, **{"with": ["addresses"]})
    check("B has the chain from A", wait("B synced", lambda: synced("B"), 2400, show=lambda: st("B")), f"{st('B')} in {time.time() - t:.0f} s")
    top = min(call(n, "chains.status", key=KEY)["tip"] and int(call(n, "chains.status", key=KEY)["tip"]) for n in "AB")
    same = all(call("A", "explorer.block", chain=KEY, id=str(x))["hash"] == call("B", "explorer.block", chain=KEY, id=str(x))["hash"] for x in (1, 16_844, 200_000, top))
    check("A and B hold the same blocks", same and top > 338_000, f"to {top}")

    print("4. From version 15 both seal it", flush=True)
    wait("version 15", lambda: min(h("A"), h("B")) >= FROM, 1800, show=lambda: f"A {h('A')} B {h('B')}")
    for n in "AB":
        call(n, "arc.earn", chain=KEY, on=True)
    check("listed for the chain", seal("A")["listed"] and seal("B")["listed"])
    states = lambda n: [s["state"] for s in seal(n)["segments"]]
    show = lambda: f"height {h('A')}; A {dict((s, states('A').count(s)) for s in set(states('A')))} B {dict((s, states('B').count(s)) for s in set(states('B')))}; {str(seal('B')['note'])[:90]}"
    check("B's copies earn", wait("B earning", lambda: "earning" in states("B"), 3600, show=show), show())
    segs = call("A", "explorer.arc_segments", limit=500)["segments"]
    fam = {f: sum(1 for s in segs if s["chain"] == KEY and s["family"] == f) for f in ("blocks", "coins")}
    check("blocks listed", fam["blocks"] > 0, str(fam))
    check("coins listed", wait("coins listed", lambda: any(s["chain"] == KEY and s["family"] == "coins" for s in call("A", "explorer.arc_segments", limit=500)["segments"]), 1800, show=show))
    paid = lambda: [e for e in call("A", "explorer.arc_payouts", blocks=1152)["earners"] if e.get("address") == pays["B"] and e.get("paid", 0) > 0]
    check("B is paid", wait("B paid", paid, 2400, show=show), json.dumps(paid())[:300])

    print("5. C never installs it: borrowed", flush=True)
    start("C", peer="A", settings=sp)
    call("C", "wallet.create")
    caddr = None

    def c_addr():
        nonlocal caddr
        s = call("C", "start.status")
        caddr = s.get("address") if (s.get("chain") or {}).get("key") == "arctest" else None
        return caddr
    wait("C's ARCADE address", c_addr, 300)
    call("A", "wallet.send", chain="arctest", to=caddr, amount=200_000_000, send=True)
    call("A", "wallet.send", chain="arctest", to=pays["A"], amount=200_000_000, send=True)
    for n, tag in (("A", "turnipa"), ("C", "turnipc")):
        wait(f"{n} claims a handle", lambda: call(n, "tag.claim", tag=tag), 300)
        check(f"{n}'s handle", wait(f"@{tag}", lambda: (call(n, "start.status").get("claim") or {}).get("status") == "confirmed", 600))
    call("C", "borrow.set", on=True)
    call("C", "borrow.set", on=True, chain=KEY)
    row = lambda: next((c for c in call("C", "borrow.status")["chains"] if c["key"] == KEY), {})
    check("C borrows the chain", wait("C borrows", lambda: row().get("borrowed") is True, 900, show=lambda: json.dumps(row())[:200]), json.dumps({k: row().get(k) for k in ("tip", "state", "installed")}))
    b = call("A", "explorer.block", chain=KEY, id="200000")
    txid = b["txs"][-1]["txid"]
    wait("C reads a block", lambda: call("C", "explorer.block", chain=KEY, id="200000")["hash"] == b["hash"], 300)
    check("the same block", call("C", "explorer.block", chain=KEY, id="200000")["hash"] == b["hash"])
    ta, tc = (call(n, "explorer.tx", chain=KEY, txid=txid) for n in "AC")
    # Who spent an output is the keeper's to name: a borrowing arcade says only that the lender calls it spent.
    outs = lambda t: [(o["vout"], o["value"], o.get("address"), bool(o.get("spent_by"))) for o in t["outputs"]]
    check("the same transaction", ta["height"] == tc["height"] == 200_000 and outs(ta) == outs(tc))
    addr = None
    # A lender's answer holds at most 5,000 of an address's coins: not a miner's or a faucet's.
    few = lambda a: (lambda r: 0 < r["tx_count"] < 400 and r["balance"] > 0)(call("A", "explorer.address", chain=KEY, address=a))
    for x in range(200_000, 200_200):  # the first block from here that pays such an address
        for t in call("A", "explorer.block", chain=KEY, id=str(x))["txs"]:
            addr = addr or next((o["address"] for o in call("A", "explorer.tx", chain=KEY, txid=t["txid"])["outputs"] if o.get("address") and few(o["address"])), None)
        if addr:
            break
    check("an address to ask about", addr)
    if addr:
        bal = lambda n: call(n, "explorer.address", chain=KEY, address=addr).get("balance")
        wait("C reads an address", lambda: bal("C") == bal("A"), 300)
        check("the same balance", bal("C") == bal("A"), f"{addr} {bal('A')} {bal('C')}")
    for n in list(procs):
        stop(n)
    print("RESULT:", "PASS" if not fails else "FAIL", fails, flush=True)
    return 1 if fails else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    finally:
        for n in list(procs):
            try:
                stop(n)
            except Exception:
                pass
