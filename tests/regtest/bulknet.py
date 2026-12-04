#!/usr/bin/env python3
"""Bulk streams get a lane of their own (svclane.rs Class::Bulk), on a closed network: two arcades, B dials A. B answers
"talk" (small answers 100 ms apart, as a voice turn's audio comes) and "kiko-os-x" (a bulk service, svclane::bulk_service:
large blob pieces, as an OS update's parts come).

Every link's turn of chores is made slow (ARCADE_TEST_TURN_DELAY_MS=1500 on both), as a busy link's is.

1. The bulk lane comes up with the link beside the service lane (both ends say "bulk": true): one of each.
2. A bulk download from B arrives whole, and while it runs a "talk" stream from B stays quick: its first answer and every
   gap stay well under the turn's delay (before bulk lanes the download's pieces shared the service lane with it).
3. B restarts without lanes: no lane of either kind, and both asks still answer over the mesh link.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 bulknet.py ARCADED WORKDIR"
"""
import json, os, shutil, socket, subprocess, sys, threading, time

EXE, WORK = sys.argv[1], sys.argv[2]
PORTS = {"A": (18785, 18795), "B": (18786, 18796)}
DELAY_MS = 1500
N, EVERY = 30, 0.1
procs = {}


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


def start(n, peer=None, lanes=True):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds"]
    if peer:
        args += ["--mesh-peer", f"127.0.0.1:{PORTS[peer][1]}"]
    env = dict(os.environ, ARCADE_TEST_TURN_DELAY_MS=str(DELAY_MS))
    if not lanes:
        env["ARCADE_SVC_LANE"] = "0"
    log = open(os.path.join(WORK, f"{n}.log"), "a")
    procs[n] = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT, env=env)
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


def talk_helper(n):
    """Attach "talk" on arcade n: every request is answered with N small answers, EVERY seconds apart."""
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps({"cmd": "svc.attach", "service": "talk"}) + "\n").encode())
    f = s.makefile("rw")
    first = json.loads(f.readline())
    if not first.get("ok"):
        raise RuntimeError(f"attach: {first}")
    lock = threading.Lock()

    def answer(rid):
        for i in range(N):
            with lock:
                f.write(json.dumps({"out": {"id": rid, "ev": {"i": i, "pcm": "A" * 6400}, "end": i == N - 1}}) + "\n")
                f.flush()
            time.sleep(EVERY)

    def serve():
        try:
            for line in f:
                m = json.loads(line)
                if "in" in m:
                    threading.Thread(target=answer, args=(m["in"]["id"],), daemon=True).start()
        except Exception:
            pass

    threading.Thread(target=serve, daemon=True).start()


def stream(asker, to):
    """One streamed ask: (seconds to the first answer, the longest gap between answers, answers in order?)."""
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(120)
    s.connect(os.path.join(home(asker), "arcaded.sock"))
    t0 = time.time()
    s.sendall((json.dumps({"cmd": "svc.ask", "stream": True, "to": to, "service": "talk", "body": {}}) + "\n").encode())
    at, seen, last = [], [], {}
    for line in s.makefile():
        m = json.loads(line)
        if "ok" in m:
            if not m["ok"]:
                raise RuntimeError(m.get("error"))
            last = m["result"].get("last") or m["result"]
            last = last.get("ev", last)
            break
        at.append(time.time() - t0)
        seen.append(m.get("ev", m).get("i"))
    s.close()
    gaps = [b - a for a, b in zip(at, at[1:])]
    # the last answer (the one with "end") is the ask's result, not a line of the stream
    return at[0], max(gaps), seen == list(range(N - 1)) and last.get("i") == N - 1, len(at)


def wait(what, cond, secs):
    t = time.time()
    while time.time() - t < secs:
        try:
            if cond():
                return True
        except Exception as e:
            print("   ", what, ":", e)
        time.sleep(1)
    print(f"  timed out: {what}")
    return False


def row(a, node):
    return next((x for x in call(a, "mesh.overview")["arcades"] if x["node"] == node), {})



BULK_PIECES, BULK_SIZE = 3000, 48 * 1024
# over the mesh link (no lanes), slowed by the test's turn delay: a smaller one
FALLBACK_PIECES = 120


def bulk_helper(n, pieces=None):
    """Attach "kiko-os-x" on arcade n: every request is answered with BULK_PIECES blobs of BULK_SIZE bytes, at once."""
    import base64
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps({"cmd": "svc.attach", "service": "kiko-os-x"}) + "\n").encode())
    f = s.makefile("rw")
    first = json.loads(f.readline())
    if not first.get("ok"):
        raise RuntimeError(f"attach: {first}")
    piece = base64.b64encode(os.urandom(BULK_SIZE)).decode()
    count = pieces or BULK_PIECES
    lock = threading.Lock()

    def answer(rid):
        for i in range(count):
            with lock:
                f.write(json.dumps({"out": {"id": rid, "ev": {"i": i}, "blob": piece, "end": i == count - 1}}) + "\n")
                f.flush()

    def serve():
        try:
            for line in f:
                m = json.loads(line)
                if "in" in m:
                    threading.Thread(target=answer, args=(m["in"]["id"],), daemon=True).start()
        except Exception:
            pass

    threading.Thread(target=serve, daemon=True).start()


def download(asker, to, out):
    """One bulk ask: how many answers came (out["n"]) and whether it finished (out["ok"])."""
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(300)
    s.connect(os.path.join(home(asker), "arcaded.sock"))
    t0 = time.time()
    s.sendall((json.dumps({"cmd": "svc.ask", "stream": True, "to": to, "service": "kiko-os-x", "body": {}}) + "\n").encode())
    n = 0
    for line in s.makefile():
        m = json.loads(line)
        if "ok" in m:
            out["ok"] = m["ok"]
            out["err"] = m.get("error")
            break
        n += 1
    out["n"], out["secs"] = n, time.time() - t0
    s.close()


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    fails = []

    def check(name, cond):
        print(("  ok   " if cond else "  FAIL ") + name)
        if not cond:
            fails.append(name)

    start("A")
    start("B", peer="A")
    for n in "AB":
        talk_helper(n)
        bulk_helper(n)
    ida, idb = (call(n, "status")["node_id"] for n in "AB")
    quick = DELAY_MS / 1000 / 3

    print("1. Lanes come up")
    check("A has B's link", wait("A's link", lambda: row("A", idb).get("linked"), 120))
    check("a service lane and a bulk lane (both ends)", wait("lanes", lambda: all(row(a, b).get(k, 0) >= 1 for a, b in (("A", idb), ("B", ida)) for k in ("svc_lanes", "bulk_lanes")), 30))
    check("one of each", row("A", idb).get("svc_lanes") == 1 and row("A", idb).get("bulk_lanes") == 1)

    print("2. A download beside a voice stream")
    for _ in range(2):
        out = {}
        t = threading.Thread(target=download, args=("A", idb, out))
        t.start()
        time.sleep(0.5)
        first, gap, order, n = stream("A", idb)
        t.join(300)
        print(f"    talk during the download: first answer {first:.2f} s, longest gap {gap:.2f} s; download {out.get('n')} pieces in {out.get('secs', 0):.1f} s")
        check("the download arrives whole", out.get("ok") and out.get("n") == BULK_PIECES)
        check("talk whole and in order", order)
        check(f"talk stays quick beside it (first and gaps under {quick:.1f} s)", first < quick and gap < quick)

    print("3. B without lanes")
    stop("B")
    wait("down", lambda: not row("A", idb).get("linked"), 60)
    start("B", peer="A", lanes=False)
    talk_helper("B")
    bulk_helper("B", pieces=FALLBACK_PIECES)
    check("linked again", wait("link", lambda: row("A", idb).get("linked"), 120))
    out = {}
    download("A", idb, out)
    check("a (smaller) download still arrives whole over the mesh link", out.get("ok") and out.get("n") == FALLBACK_PIECES)
    check("no lane of either kind", row("A", idb).get("svc_lanes") == 0 and row("A", idb).get("bulk_lanes") == 0)

    for n in list(procs):
        stop(n)
    print("\nFAILED: " + "; ".join(fails) if fails else "\nall passed")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
