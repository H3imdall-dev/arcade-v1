#!/usr/bin/env python3
"""A light client (a browser) publishes a picture (lightsvc::send_bringing) on a closed ARCADE chain of two arcades.

A writes the chain; it builds a blob's transaction without sending it, so the bytes are nowhere but with the browser.
- The browser hands B the transaction without its bytes: refused, as before.
- With other bytes: refused, and B holds nothing.
- With its bytes (more than one slice of them): pooled, in a block, and both arcades have the picture.

TESTS is arcaded's test program (cargo test -p arcaded --no-run), which plays the browser.
Run inside: unshare -Urn sh -c "ip link set lo up; python3 lightblobnet.py ARCADED WORKDIR TESTS"
"""
import hashlib, json, os, random, shutil, socket, subprocess, sys, time

EXE, WORK, TESTS = sys.argv[1:4]
PORTS = {"A": (18881, 18891), "B": (18882, 18892)}
procs = {}
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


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


def call(n, cmd, timeout=60, **p):
    p["cmd"] = cmd
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(timeout)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps(p) + "\n").encode())
    r = json.loads(s.makefile().readline())
    s.close()
    if not r.get("ok"):
        raise RuntimeError(f"{n} {cmd}: {r.get('error')}")
    return r["result"]


def start(n, settings=None):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds"]
    if n != "A":
        args += ["--mesh-peer", f"127.0.0.1:{PORTS['A'][1]}"]
    if settings:
        args += ["--arc-local", settings]
    log = open(os.path.join(WORK, f"{n}.log"), "a")
    procs[n] = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT)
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
        time.sleep(3)
    print(f"  timed out: {what}")
    return False


def h(n="A"):
    return call(n, "arc.status")["height"]


def browser(tx, blob):
    path = os.path.join(WORK, "blob")
    open(path, "wb").write(blob)
    out = subprocess.run([TESTS, "--ignored", "--nocapture", "--exact", "lightsvc::tests::a_browser_sends_a_blob_for_a_net_test"],
                         env={**os.environ, "LIGHT_ADDR": f"127.0.0.1:{PORTS['B'][1]}", "LIGHT_HEX": tx, "LIGHT_BLOB": path}, capture_output=True, text=True, timeout=120).stdout
    line = next(l for l in out.splitlines() if "answer " in l)
    return json.loads(line[line.index("answer ") + 7:])


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    fails = []

    def check(name, cond):
        print(("  ok   " if cond else "  FAIL ") + name)
        if not cond:
            fails.append(name)

    start("A")
    ida = call("A", "status")["node_id"]
    call("A", "wallet.create")
    a_arc = b58check(0x53, b58decode(call("A", "start.status")["address"]))
    stop("A")
    settings = {
        "net": "arctest",
        "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32, "beacon_2": "04" * 32, "difficulty": "1099511627776"},
        "holders": [{"key": ida, "bytes": 1 << 30, "pay": a_arc}],
        "steps_per_second": 1_000_000,
        "block_seconds": 2,
        "rules": [[3, 0], [4, 1], [5, 2]],
        "blob_window": 40,
        "blob_temporary": 3600,
    }
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    for n in "AB":
        start(n, settings=sp)
        call(n, "chains.add", key="arctest")

    print("1. A writes until it can spend (coinbase maturity)")
    picture = b"RIFF" + random.Random(7).randbytes(150_000)
    quote = lambda: call("A", "arc.blob_publish", hex=picture.hex(), type="image/webp", **{"class": 0})
    if not wait("A can pay for it", lambda: quote()["hex"], 1500, show=lambda: f"height A {h()}"):
        return 1
    wait("B has the chain", lambda: h("B") >= h("A") - 1, 300)
    q = quote()
    blob, txid = q["blob"], q["txid"]
    has = lambda n: call(n, "arc.blob", id=blob)["hex"] == picture.hex()

    print("2. the browser hands it to B")
    r = browser(q["hex"], b"x" * 100)
    check("with other bytes: refused", "aren't a blob this transaction brings" in r.get("err", ""))
    broken = q["hex"][:-8] + "ffffffff"  # another lock time: the signature no longer holds
    r = browser(broken, picture)
    check("a transaction the pool refuses: refused", r.get("err", "").startswith("refused: "))
    try:
        call("B", "tx.broadcast", chain="arctest", hex=q["hex"])
        refused = False
    except RuntimeError as e:
        refused = "isn't here" in str(e)
    check("and its bytes were let go (without them: refused)", refused)
    r = browser(q["hex"], picture)
    print("   ", r)
    check("with its bytes: pooled", r.get("txid") == txid and r.get("blob") == blob)

    print("3. a block brings it")
    check("in a block", wait("its block", lambda: (call("A", "explorer.tx", chain="arctest", txid=txid, local=True).get("height") or 0) > 0, 300))
    for n in "AB":
        check(f"{n} has the picture", wait(f"{n}'s copy", lambda: has(n), 60))

    for n in list(procs):
        stop(n)
    print("RESULT:", "PASS" if not fails else "FAIL", fails)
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
