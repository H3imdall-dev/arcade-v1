#!/usr/bin/env python3
"""Shared "mark as sensitive" (screenmarks.rs) on a closed network: three arcades, B linked to A and C.

- A marks an item (by its sha256): A lists it and tells the mesh; B has A's mark, and C too, passed on by B.
- A marks a second item and unmarks the first: B and C follow (the change goes within about a minute).
- B ignores A's marks: the item counts 0 there; counting A again brings it back. B shows it anyway ("ok"): its own word.
- A restart of B keeps what it heard, and A's marks survive a restart of A.
- Bad input is refused: a short hash, a path that isn't content, an unknown verdict.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 marksnet.py ARCADED WORKDIR"
"""
import hashlib, json, os, shutil, socket, subprocess, sys, time

EXE, WORK = sys.argv[1], sys.argv[2]
PORTS = {"A": (18781, 18791), "B": (18782, 18792), "C": (18783, 18793)}
procs = {}
X = hashlib.sha256(b"a picture someone marked").hexdigest()
Y = hashlib.sha256(b"a text someone marked").hexdigest()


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


def refused(n, cmd, **p):
    try:
        call(n, cmd, **p)
        return False
    except RuntimeError as e:
        print("    refused:", e)
        return True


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


def by(n, sha):
    return [m["arcade"] for m in call(n, "screening.marks", sha=sha)["item"]["marked_by"]]


def counted(n, sha):
    return call(n, "screening.marks", sha=sha)["item"]["counted"]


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
    check("B links to A and C", wait("B's links", lambda: {ida, idc} <= {a["node"] for a in call("B", "mesh.overview")["arcades"] if a["linked"]}, 120))

    print("1. A marks an item")
    m0 = call("A", "screening.marks")
    check("A: nothing marked at first", m0["marks"] == [] and m0["heard"] == {"arcades": 0, "items": 0})
    r = call("A", "screening.mark", sha=X)
    print("    A's mark:", json.dumps(r))
    check("A: marked, and told", r["now"] == "sensitive" and r["told"] is True)
    m = call("A", "screening.marks", sha=X)
    check("A: lists it, sent to the mesh", [x["sha"] for x in m["marks"]] == [X] and m["sent_at"] and m["item"]["own"] == "sensitive")
    check("B: has A's mark", wait("B hears", lambda: by("B", X) == [ida], 60))
    check("B: counted once, not strong (A seals nothing)", (lambda i: i["counted"] == 1 and i["strong"] is False and i["own"] is None)(call("B", "screening.marks", sha=X)["item"]))
    check("C: has A's mark too, passed on by B", wait("C hears", lambda: by("C", X) == [ida], 60))
    check("B: heard 1 arcade, 1 item", call("B", "screening.marks")["heard"] == {"arcades": 1, "items": 1})

    print("2. A marks another and unmarks the first")
    call("A", "screening.mark", sha=Y)
    r = call("A", "screening.mark", sha=X, verdict="")
    check("A: unmarked X", r["was"] == "sensitive" and r["now"] == "")
    check("A: lists only Y", [x["sha"] for x in call("A", "screening.marks")["marks"]] == [Y])
    t = time.time()
    check("B: follows (X dropped, Y marked)", wait("B follows", lambda: by("B", X) == [] and by("B", Y) == [ida], 150))
    print(f"    followed in {time.time() - t:.0f} s")
    check("C: follows", wait("C follows", lambda: by("C", X) == [] and by("C", Y) == [ida], 60))

    print("3. B decides for itself")
    call("B", "screening.marks_ignore", arcade=ida)
    check("B: A ignored, Y counts 0", counted("B", Y) == 0 and call("B", "screening.marks")["ignore"][0]["arcade"] == ida)
    call("B", "screening.marks_ignore", arcade=ida, on=False)
    check("B: A counted again", counted("B", Y) == 1 and call("B", "screening.marks")["ignore"] == [])
    r = call("B", "screening.mark", sha=Y, verdict="ok")
    check("B: shows Y anyway (not told)", r["now"] == "ok" and r["told"] is False and call("B", "screening.marks")["allow"] == [Y])
    check("B: its own list stays empty", call("B", "screening.marks")["marks"] == [])
    check("A: B's choice isn't told to A", call("A", "screening.marks")["heard"]["items"] == 0)

    print("4. restarts")
    time.sleep(35)  # what an arcade heard is saved every 30 s
    stop("B")
    start("B", peer="A")
    check("B: still has A's mark of Y after a restart", by("B", Y) == [ida])
    check("B: still shows Y anyway", call("B", "screening.marks", sha=Y)["item"]["own"] == "ok")
    stop("A")
    start("A")
    check("A: its mark survives a restart", [x["sha"] for x in call("A", "screening.marks")["marks"]] == [Y])

    print("5. bad input")
    check("a short hash", refused("A", "screening.mark", sha="abc"))
    check("a path that isn't content", refused("A", "screening.mark", path="/etc/passwd"))
    check("an unknown verdict", refused("A", "screening.mark", sha=X, verdict="illegal"))
    check("nothing named", refused("A", "screening.mark"))
    check("ignore needs a node id", refused("B", "screening.marks_ignore", arcade="me"))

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
