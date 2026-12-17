#!/usr/bin/env python3
"""Browsers on the mesh (browsers.rs) on a closed network: three arcades, B linked to A and C; two browsers link to A.

- Nobody has browsers at first.
- Two browsers link to A: one with no @handle, one that says `unlisted` in its hello. Neither is listed in
  mesh.overview's `browsers` at A, B (linked to A) or C (not linked to A); each counts 2 new users through A
  (`new_users`). Neither's mesh id (nor its first 16 hex) is anywhere in the other arcades' overview, nor in A's but
  for its own light_clients.
- Without an @handle a browser is refused chain data, and told the chains A serves.
- They leave: counted nowhere.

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


def new_users(n):
    return {x["node"]: x["count"] for x in call(n, "mesh.overview").get("new_users", [])}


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
    check("none counted", not any(new_users(n) for n in "ABC"))

    print("2. two browsers link to A: one with no @handle, one unlisted")
    run = lambda **env: subprocess.Popen([TESTS, "--ignored", "--nocapture", "--exact", "lightsvc::tests::a_browser_for_a_net_test"],
                                         env={**os.environ, "LIGHT_ADDR": f"127.0.0.1:{PORTS['A'][1]}", "LIGHT_SECS": "140", **env}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    p = run()
    q = run(LIGHT_KEY="91", LIGHT_UNLISTED="1")
    t = time.time()
    for n in "ABC":
        check(f"{n}: counts 2 new users through A", wait(f"{n}'s count", lambda: new_users(n) == {ida: 2}, 90))
    print(f"    everywhere in {time.time() - t:.0f} s")
    ids = [c["node"] for c in call("A", "mesh.overview")["light_clients"]]
    check("A has both", len(ids) == 2 and any(c["unlisted"] for c in call("A", "mesh.overview")["light_clients"]))
    for n in "ABC":
        ov = call(n, "mesh.overview")
        check(f"{n}: lists neither", ov["browsers"] == [])
        ov.pop("light_clients", None)
        text = json.dumps(ov)
        check(f"{n}: no mesh id of theirs in it", not any(i in text or i[:16] in text for i in ids))

    print("3. they leave")
    out = p.communicate(timeout=200)[0]
    q.communicate(timeout=200)
    check("refused chain data, told the chains", '"err":"index data is only shared' in out and '{"err":null,"id":1}' in out)
    t = time.time()
    for n in "ABC":
        check(f"{n}: gone", wait(f"{n} drops them", lambda: not new_users(n) and not browsers(n), 180))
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
