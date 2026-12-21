#!/usr/bin/env python3
"""Parent and child arcades (crate::arcparent, arc.parent / arc.children) on a closed local ARCADE chain: A writes the
chain, B runs its own copy and names A's address as its parent. Checks the setting: what it answers and what B will
register, that arc.earning carries it, that an address of B's own, a bad address and an unheld @tag are refused, that
it outlives a restart, that it clears, and that A's arc.children answers.

A closed net never completes a 10,000-block range, so no segment is listed and nothing registers here: that the
registry pays an owner where its newest proved batch says is the unit test
registry::tests::an_owner_is_paid_where_its_newest_batch_says (arcade-arc).

Run inside: unshare -Urn sh -c "ip link set lo up; python3 parentnet.py ARCADED WORKDIR"
"""
import hashlib, json, os, shutil, socket, subprocess, sys, time

EXE, WORK = sys.argv[1], sys.argv[2]
PORTS = {"A": (18761, 18771), "B": (18762, 18772)}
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


def call(n, cmd, **p):
    p["cmd"] = cmd
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(60)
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





def err(n, cmd, **p):
    try:
        call(n, cmd, **p)
        return None
    except Exception as e:
        return str(e)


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
        "segment_bytes": 4096,
        "audit_period": 120,
    }
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    res = {}
    start("A", settings=sp)
    call("A", "chains.add", key="arctest")
    start("B", peer="A", settings=sp)
    call("B", "wallet.create")
    b_arc = b58check(0x53, b58decode(call("B", "start.status")["address"]))
    call("B", "chains.add", key="arctest")
    wait("B's ARCADE chain", lambda: call("B", "arc.status")["height"] > 3, 300)

    s0 = call("B", "arc.parent")
    print("1. no parent:", json.dumps(s0))
    res["1: no parent at first"] = s0["parent"] is None and s0["switching"] is False
    s1 = call("B", "arc.parent", address=a_arc)
    print("2. parent A:", json.dumps(s1))
    res["2: the parent is kept and is what B will register"] = s1["parent"] == {"tag": None, "address": a_arc} and s1["will_register"] == a_arc
    res["2: the note says it pays the parent from the next registration"] = "next registration" in s1["note"] and a_arc in s1["note"]
    e = call("B", "arc.earning")
    res["3: arc.earning carries the parent"] = isinstance(e.get("parent"), dict) and (e["parent"].get("parent") or {}).get("address") == a_arc
    own, bad, tag = err("B", "arc.parent", address=b_arc), err("B", "arc.parent", address="notanaddress"), err("B", "arc.parent", tag="nobodyholdsthis")
    print("4. refusals:", own, "|", bad, "|", tag)
    res["4: B's own address is refused"] = own is not None and "account of this arcade" in own
    res["4: a bad address is refused"] = bad is not None
    res["4: an @tag nobody holds is refused"] = tag is not None
    res["4: refusals change nothing"] = call("B", "arc.parent")["parent"] == {"tag": None, "address": a_arc}
    stop("B")
    start("B", peer="A", settings=sp)
    res["5: it outlives a restart"] = call("B", "arc.parent")["parent"] == {"tag": None, "address": a_arc}
    c = call("A", "arc.children")
    print("6. A's children:", json.dumps(c))
    res["6: A's arc.children answers (nothing registers on a closed net)"] = c["children"] == [] and a_arc in c["addresses"]
    s2 = call("B", "arc.parent", tag="")
    res["7: tag \"\" clears it; B registers its own address again"] = s2["parent"] is None and s2["will_register"] == b_arc
    for n in list(procs):
        stop(n)
    print()
    for k, v in res.items():
        print(("PASS " if v else "FAIL ") + k)
    sys.exit(0 if all(res.values()) else 1)


if __name__ == "__main__":
    main()
