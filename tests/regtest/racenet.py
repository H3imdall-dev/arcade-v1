#!/usr/bin/env python3
"""The block race switch (arc.race, crate::arcrace; docs/proposals/ARCADE-CPU.md part 3) on a closed ARCADE chain with
the real proof of time (Chia's VDF). Three holders of equal weight; no time keeper.

1. Unset, the switch follows the CPU level (on at balanced, off at low). A keeps it on; B and C turn it off: the chain moves on A's blocks, and B and C
   never run a proof of time of their own (no "arc proof of time" thread seen, no proof started or stopped).
2. A turns it off too: nobody races until the tip has waited the stall time (ARCADE_ARC_RACE_STALL_S, 20 s here), then
   they race after all ("racing for this block"), and the chain still moves, every gap at least the stall time.
3. The switch is kept over a restart.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 racenet.py ARCADED WORKDIR" """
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



BLOCKS_1, BLOCKS_2 = 10, 3
STALL = 20
# Part 1: a stall time far above the test chain's 30-second blocks, so only the switch decides. Part 2: 20 s.
ENV_1 = {"ARCADE_ARC_RACE_STALL_S": "3600"}
ENV = {"ARCADE_ARC_RACE_STALL_S": str(STALL)}


def tip(n):
    return call(n, "arc.status")["height"]


def log(n):
    return open(os.path.join(WORK, f"{n}.log")).read()


def proof_threads(n):
    d = f"/proc/{procs[n].pid}/task"
    k = 0
    for t in os.listdir(d):
        try:
            k += open(f"{d}/{t}/comm").read().startswith("arc proof of ti")
        except OSError:
            pass
    return k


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
    settings = {"net": "arctest", "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32,
                "beacon_2": "04" * 32, "difficulty": str(4_500_000_000_000_000)},
                "holders": [{"key": ids[n], "bytes": 1 << 30, "pay": pays[n]} for n in "ABC"],
                "steps_per_second": 300_000, "block_seconds": 30, "segment_bytes": 4096, "audit_period": 120, "time": "vdf"}
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    start("A", settings=sp, env=ENV_1)
    check("unset, it is on at the balanced CPU level", call("A", "arc.race")["on"] is True)
    call("A", "chains.add", key="arctest")
    for n in "BC":
        start(n, peer="A", settings=sp, env=ENV_1)
        if n == "B":
            call("B", "cpu.set", level="low")
            check("and off at low", call("B", "arc.race")["on"] is False)
            call("B", "cpu.set", level="balanced")
        # turned off before the chain is added, so it never starts a proof
        call(n, "arc.race", on=False)
        call(n, "chains.add", key="arctest")

    print("1. Only A races", flush=True)
    check("B and C turned it off", all(call(n, "arc.race")["on"] is False for n in "BC"))
    check("arc.status shows it", call("B", "arc.status")["race"]["on"] is False)
    check("A's is on", call("A", "arc.race")["on"] is True)
    seen = {"B": 0, "C": 0}

    def moved():
        for n in "BC":
            seen[n] = max(seen[n], proof_threads(n))
        return tip("A") >= BLOCKS_1
    check(f"{BLOCKS_1} blocks", wait("blocks", moved, 1200))
    print("    most proof threads seen: B", seen["B"], "C", seen["C"], "A", proof_threads("A"), flush=True)
    check("B and C ran no proof of time", seen["B"] == 0 and seen["C"] == 0)
    check("nor stopped one", all("stopped a proof of time" not in log(n) for n in "BC"))
    g = call("A", "arc.status")["gaps"]
    print("    writers:", json.dumps(g["writers"]), flush=True)
    check("every block's writer is A", all(w["writer"] == ids["A"] for w in g["writers"]))

    print("2. Nobody races: the stall guard", flush=True)
    call("A", "arc.race", on=False)
    # Again with a 20-second stall time.
    for n in "ABC":
        stop(n)
    start("A", settings=sp, env=ENV)
    for n in "BC":
        start(n, peer="A", settings=sp, env=ENV)
    marks = {n: len(log(n)) for n in "ABC"}
    h0 = tip("A")
    t0 = time.time()
    check(f"{BLOCKS_2} more blocks", wait("blocks", lambda: tip("A") >= h0 + BLOCKS_2, 1200))
    took = time.time() - t0
    said = sum(log(n)[marks[n]:].count("racing for this block") for n in "ABC")
    print(f"    {BLOCKS_2} blocks in {took:.0f} s; stall guard said {said} times", flush=True)
    check("the stall guard raced", said >= BLOCKS_2)
    # The first may come at once (a proof A started while it still raced); every later one waits the stall time.
    check("the blocks after the first waited the stall time", took >= (BLOCKS_2 - 1) * STALL)

    print("3. Kept over a restart", flush=True)
    call("B", "arc.race", on=True)
    stop("B")
    start("B", peer="A", settings=sp, env=ENV)
    check("B's switch is still on", call("B", "arc.race")["on"] is True)
    check("A's is still off", call("A", "arc.race")["on"] is False)
    for n in list(procs):
        stop(n)
    print("\nFAILED: " + "; ".join(fails) if fails else "\nall passed", flush=True)
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
