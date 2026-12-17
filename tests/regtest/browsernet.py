#!/usr/bin/env python3
"""Browsers on the mesh (browsers.rs) on a closed network: three arcades, B linked to A and C; a browser links to A.

- Nobody has browsers at first.
- The browser links to A: A, B (linked to A) and C (not linked to A) each list it once in mesh.overview's `browsers`,
  through A, with no @handle and no address. It is none of their arcades.
- Without an @handle it is refused chain data, and told the chains A serves.
- It leaves: gone everywhere.

TESTS is arcaded's test program (cargo test -p arcaded --no-run), which plays the browser.
Run inside: unshare -Urn sh -c "ip link set lo up; python3 browsernet.py ARCADED WORKDIR TESTS"
"""
import json, os, shutil, socket, subprocess, sys, time

EXE, WORK, TESTS = sys.argv[1:4]
PORTS = {"A": (18861, 18871), "B": (18862, 18872), "C": (18863, 18873)}
procs = {}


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


def start(n, peer=None):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds"]
    if peer:
        args += ["--mesh-peer", f"127.0.0.1:{PORTS[peer][1]}"]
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


def browsers(n):
    return call(n, "mesh.overview")["browsers"]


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
    start("C", peer="B")
    ida, idb, idc = (call(n, "status")["node_id"] for n in "ABC")

    print("1. nobody has browsers")
    check("B links to A and C", wait("B's links", lambda: {ida, idc} <= {a["node"] for a in call("B", "mesh.overview")["arcades"] if a["linked"]}, 120))
    check("none listed", not any(browsers(n) for n in "ABC"))

    print("2. a browser links to A")
    p = subprocess.Popen([TESTS, "--ignored", "--nocapture", "--exact", "lightsvc::tests::a_browser_for_a_net_test"],
                         env={**os.environ, "LIGHT_ADDR": f"127.0.0.1:{PORTS['A'][1]}", "LIGHT_SECS": "140"}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    t = time.time()
    for n in "ABC":
        check(f"{n}: lists it", wait(f"{n}'s browsers", lambda: len(browsers(n)) == 1, 90))
    print(f"    everywhere in {time.time() - t:.0f} s")
    for n in "ABC":
        b = (browsers(n) or [{}])[0]
        check(f"{n}: through A, no @handle", b.get("via") == [ida] and b.get("tag") is None and b.get("app") == "Arcade Browser 9.9.9")
        check(f"{n}: no address in it", set(b) == {"id", "app", "since", "tag", "via"})
        check(f"{n}: not one of the arcades", not any(a["node"].startswith(b.get("id", "?")) for a in call(n, "mesh.overview")["arcades"]))

    print("3. it leaves")
    out = p.communicate(timeout=200)[0]
    check("refused chain data, told the chains", '"err":"index data is only shared' in out and '{"err":null,"id":1}' in out)
    t = time.time()
    for n in "ABC":
        check(f"{n}: gone", wait(f"{n} drops it", lambda: not browsers(n), 180))
    print(f"    gone everywhere in {time.time() - t:.0f} s")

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
