#!/usr/bin/env python3
"""Late candidates (docs/BLOCKGAPS.md A) and arc.status's gaps (E) on a closed ARCADE chain with the real proof of time
(Chia's VDF). Three holders of equal weight write; A is also a time keeper.

Every height is made unlucky (ARCADE_ARC_TEST_PLAUSIBLE: no draw passes as one that could win, as about 1 height in 20
on the testnet), and the late wait is 5 s instead of 90 (ARCADE_ARC_LATE_SECS). B and C prove 4 times slower than A
(ARCADE_ARC_TEST_SLOW_PROOF), as a slow machine beside a fast keeper: the keeper's proof is ready first.

1. Late candidates on: once a tip is 5 s old with no likely draw heard, B and C announce theirs; A's keeper takes them
   and proves the lowest, and B and C write blocks with its proofs. arc.status has the gaps and prover speeds.
2. Late candidates off (ARCADE_ARC_LATE_CANDS=0, as before this change): nobody announces, the keeper proves nothing,
   every writer proves alone; the chain still goes on.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 keepgaps.py ARCADED WORKDIR" """
import hashlib, json, os, shutil, socket, subprocess, sys, time, urllib.request

EXE, WORK = sys.argv[1:3]
PORTS = {"A": (18821, 18831), "B": (18822, 18832), "C": (18823, 18833)}
procs = {}
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
fails = []


def check(name, ok):
    print(("  ok   " if ok else "  FAIL ") + name, flush=True)
    if not ok:
        fails.append(name)


def b58decode(s):
    n = 0
    for ch in s:
        n = n * 58 + B58.index(ch)
    return n.to_bytes(25, "big")[1:21]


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


def call(n, cmd, **p):
    p["cmd"] = cmd
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(120)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps(p) + "\n").encode())
    r = json.loads(s.makefile().readline())
    s.close()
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
    procs[n] = subprocess.Popen(args, stdout=open(os.path.join(WORK, f"{n}.log"), "a"), stderr=subprocess.STDOUT, env=dict(os.environ, **(env or {})))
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


def wait(what, cond, secs):
    t = time.time()
    while time.time() - t < secs:
        try:
            if cond():
                return True
        except Exception as e:
            print("   ", what, ":", e, flush=True)
        time.sleep(2)
    print(f"  timed out: {what}", flush=True)
    return False



BLOCKS_1, BLOCKS_2 = 14, 8
TEST_ENV = {"ARCADE_ARC_TEST_PLAUSIBLE": "0.000001", "ARCADE_ARC_LATE_SECS": "5"}


def tip(n):
    return call(n, "arc.status")["height"]


def log(n):
    return open(os.path.join(WORK, f"{n}.log")).read()


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    ids, pays = {}, {}
    for n in "ABC":
        start(n)
        ids[n] = call(n, "status")["node_id"]
        call(n, "wallet.create")
        pays[n] = b58check(0x53, b58decode(call(n, "start.status")["address"]))
        stop(n)
    # Each holder 1 GiB: the best of three draws needs about 0.48 bits, steps = bits * D / W, about 2M steps here.
    settings = {"net": "arctest", "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32,
                "beacon_2": "04" * 32, "difficulty": str(4_500_000_000_000_000)},
                "holders": [{"key": ids[n], "bytes": 1 << 30, "pay": pays[n]} for n in "ABC"],
                "steps_per_second": 300_000, "block_seconds": 30, "segment_bytes": 4096, "audit_period": 120, "time": "vdf"}
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))

    def up(env):
        start("A", settings=sp, env=env)
        call("A", "chains.add", key="arctest")
        call("A", "arc.keeper", on=True)
        slow = dict(env, ARCADE_ARC_TEST_SLOW_PROOF="4")
        start("B", peer="A", settings=sp, env=slow)
        start("C", peer="A", settings=sp, env=slow)
        for n in "BC":
            call(n, "chains.add", key="arctest")

    print("1. Late candidates on", flush=True)
    up(TEST_ENV)
    check(f"{BLOCKS_1} blocks", wait("blocks", lambda: tip("A") >= BLOCKS_1, 900))
    k = call("A", "arc.keeper")
    print("    A keeper:", json.dumps(k), flush=True)
    for n in "BC":
        late = call(n, "arc.keeper")["late"]
        print(f"    {n} late:", json.dumps(late), flush=True)
        check(f"{n} announced late draws", late["announced"] >= 2)
    check("A's keeper took late draws", k["late"]["heard"] >= 2)
    check("and made proofs for them", k["made"] >= 2)
    used = sum(log(n).count("writing with a time keeper's proof") for n in "BC")
    print(f"    blocks B and C wrote with a keeper's proof: {used}", flush=True)
    check("B and C wrote blocks with the keeper's proofs", used >= 2)
    check("the keeper's VDF speed is measured", (k["speed"]["keeper_steps_per_s"] or 0) > 1000)
    g = call("A", "arc.status")["gaps"]
    print("    gaps:", json.dumps({x: g[x] for x in ("blocks", "median_s", "p95_s", "longest", "over_10_min")}), flush=True)
    check("arc.status has the gaps", g["blocks"] >= BLOCKS_1 - 1 and g["median_s"] >= 0 and len(g["writers"]) >= 2)
    check("every writer in it is a holder", all(w["writer"] in ids.values() for w in g["writers"]))
    for n in "ABC":
        stop(n)
    marks = {n: len(log(n)) for n in "ABC"}

    print("2. Late candidates off (as before)", flush=True)
    up(dict(TEST_ENV, ARCADE_ARC_LATE_CANDS="0"))
    h0 = tip("A")
    check(f"{BLOCKS_2} more blocks, each writer proving alone", wait("blocks", lambda: tip("A") >= h0 + BLOCKS_2, 1200))
    k = call("A", "arc.keeper")
    print("    A keeper:", json.dumps(k), flush=True)
    check("nothing announced or taken late", k["late"]["heard"] == 0 and all(call(n, "arc.keeper")["late"]["announced"] == 0 for n in "BC"))
    check("the keeper made no proofs (no draw it would take)", k["made"] == 0)
    g2 = call("A", "arc.status")["gaps"]
    print("    gaps over both parts:", json.dumps({x: g2[x] for x in ("blocks", "median_s", "p95_s", "longest")}), flush=True)
    after = sum(log(n)[marks[n]:].count("writing with a time keeper's proof") for n in "BC")
    check("no block used a keeper's proof", after == 0)
    for n in list(procs):
        stop(n)
    print("\nFAILED: " + "; ".join(fails) if fails else "\nall passed", flush=True)
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
