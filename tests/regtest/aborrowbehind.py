#!/usr/bin/env python3
"""A borrowed ARCADE copy behind its checked headers shows the wallet's coins from a lender, never 0 (Kiko 2026-12-03:
her coins at 9978 and 10299 read 0 while the followed tip was at 9524 of 10710). A writes the chain; C borrows it and
gets 3 ARCADE; C stops; A pays C 2 more and writes on; C starts again as a slow follower (ARCADE_BORROW_TEST_SLOW_BLOCK_MS),
so its followed tip stays below the payment. While behind, wallet.keys carries `behind`; its balance is null or, with
`lent`, counts both payments (5 ARCADE), never less. Once caught up, `behind` is gone and the balance is 5 from blocks.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 aborrowbehind.py ARCADED WORKDIR"
"""
import json, os, shutil, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

src = open(os.path.join(HERE, "aborrownet.py")).read()
# Reuse aborrownet.py's helpers (everything before main), not its run.
helpers = src.split("\ndef main():")[0]
g = {"__file__": os.path.join(HERE, "aborrownet.py")}
exec(compile(helpers, "aborrownet.py", "exec"), g)
call, start, stop, wait, borrowed, procs = g["call"], g["start"], g["stop"], g["wait"], g["borrowed"], g["procs"]
b58check, b58decode, WORK = g["b58check"], g["b58decode"], g["WORK"]
ARC = 100_000_000


def keys(n):
    return call(n, "wallet.keys", chain="arctest")


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    start("A")
    ida = call("A", "status")["node_id"]
    call("A", "wallet.create")
    a_home = call("A", "start.status")["address"]
    stop("A")
    a_arc = b58check(0x53, b58decode(a_home))
    settings = {
        "net": "arctest",
        "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32, "beacon_2": "04" * 32, "difficulty": "1099511627776"},
        "holders": [{"key": ida, "bytes": 1 << 30, "pay": a_arc}],
        "steps_per_second": 1_000_000,
        "block_seconds": 2,
    }
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    fails = []
    start("A", settings=sp)
    call("A", "chains.add", key="arctest")
    h = lambda n: call(n, "arc.status")["height"]

    print("1. A writes until it has ARCADE to spare")
    if not wait("A has 6 ARCADE", lambda: call("A", "wallet.send", chain="arctest", to=a_arc, amount=6 * ARC) is not None, 1500, show=lambda: f"height A {h('A')}"):
        return 1

    print("2. C borrows arctest and gets 3 ARCADE")
    start("C", peer="A", settings=sp)
    call("C", "wallet.create")
    if not wait("C borrows arctest", lambda: borrowed("C")[0] and (borrowed("C")[1].get("tip") or 0) > 0, 300):
        return 1
    c_arc = keys("C")[0]["address"]
    call("A", "wallet.send", chain="arctest", to=c_arc, amount=3 * ARC, send=True)
    if not wait("C sees 3 ARCADE", lambda: (keys("C")[0].get("balance") or 0) >= 3 * ARC, 300):
        return 1
    stop("C")

    print("3. With C off, A pays C 2 more and writes 40 blocks on")
    call("A", "wallet.send", chain="arctest", to=c_arc, amount=2 * ARC, send=True)
    paid_at = h("A")
    wait("A 40 blocks on", lambda: h("A") >= paid_at + 40, 600, show=lambda: f"height A {h('A')}")
    print("   paid near block", paid_at, "A at", h("A"))

    print("4. C starts again, slow: behind, its balance is a lender's reading (5) or null, never less")
    start("C", peer="A", settings=sp, env={"ARCADE_BORROW_TEST_SLOW_BLOCK_MS": "3000"})
    seen_behind, seen_lent, bad = False, False, []
    t = time.time()
    while time.time() - t < 400:
        try:
            k = keys("C")[0]
        except RuntimeError as e:
            print("   ", e)
            time.sleep(2)
            continue
        b = k.get("behind")
        if b:
            seen_behind = True
            if b.get("lent"):
                seen_lent = True
                if (k.get("balance") or 0) < 5 * ARC:
                    bad.append((b, k.get("balance")))
            elif k.get("balance") is not None:
                bad.append((b, k.get("balance")))
        elif seen_behind:
            break
        time.sleep(2)
    print("   behind seen:", seen_behind, "lent seen:", seen_lent, "bad readings:", bad[:3])
    if not seen_behind:
        fails.append("C never reported behind")
    if not seen_lent:
        fails.append("C never had a lender's reading while behind")
    if bad:
        fails.append(f"C read a wrong balance while behind: {bad[:3]}")
    if not wait("C caught up with 5 ARCADE from blocks", lambda: not keys("C")[0].get("behind") and keys("C")[0].get("balance") == 5 * ARC, 600,
                show=lambda: json.dumps(keys("C")[0].get("behind"))):
        fails.append(f"C after catching up: {keys('C')[0]}")
    print("RESULT:", "PASS" if not fails else "FAIL", fails)
    return 0 if not fails else 1


try:
    rc = main()
finally:
    for n in list(procs):
        stop(n)
sys.exit(rc)
