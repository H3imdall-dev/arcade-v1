#!/usr/bin/env python3
"""Post-quantum release signatures (docs/PQHARDEN.md 1, arccode.rs) on a closed network: releases signed with an
ed25519 key and an ML-DSA-65 key (scripts/code-publish.py --key and --pq-key), test keys trusted by --code-key and
--code-pq-key.

A trusts both test keys; B links to A and trusts both too; C links to A and trusts the test ed25519 key but not the test
ML-DSA one.

1. A release signed both ways: code.add on A takes it, code.status says pq_signed; B hears of it over the mesh with
   its pq_sig and takes it the same; C refuses it (a pq_sig
   must check, and C doesn't trust the key that made it).
2. Its pq_sig with a bit flipped: refused by code.add.
3. A release signed with ed25519 only: taken (stage 1, REQUIRE_PQ false), pq_signed false, and C takes it too.

Run inside: unshare -Urn sh -c "ip link set lo up; python3 pqrelnet.py ARCADED WORKDIR"
"""
import json, os, shutil, socket, subprocess, sys, time

EXE, WORK = sys.argv[1], sys.argv[2]
HERE = os.path.dirname(os.path.abspath(__file__))
PUBLISH = os.path.join(HERE, "..", "..", "scripts", "code-publish.py")
PORTS = {"A": (18851, 18861), "B": (18852, 18862), "C": (18853, 18863)}
procs = {}
fails = []


def check(name, ok):
    print(("  ok   " if ok else "  FAIL ") + name, flush=True)
    if not ok:
        fails.append(name)


def home(n):
    return os.path.join(WORK, n)


def raw_call(n, cmd, **p):
    p["cmd"] = cmd
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(120)
    s.connect(os.path.join(home(n), "arcaded.sock"))
    s.sendall((json.dumps(p) + "\n").encode())
    b = b""
    while not b.endswith(b"\n"):
        x = s.recv(1 << 16)
        if not x:
            break
        b += x
    s.close()
    return json.loads(b)


def call(n, cmd, **p):
    r = raw_call(n, cmd, **p)
    if not r.get("ok"):
        raise RuntimeError(f"{n} {cmd}: {r.get('error')}")
    return r["result"]


def start(n, peer=None, keys=()):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds", *keys]
    if peer:
        args += ["--mesh-peer", f"127.0.0.1:{PORTS[peer][1]}"]
    procs[n] = subprocess.Popen(args, stdout=open(os.path.join(WORK, f"{n}.log"), "a"), stderr=subprocess.STDOUT)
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
        time.sleep(1)
    print(f"  timed out: {what}", flush=True)
    return False


def sh(*a, cwd=None):
    return subprocess.run(a, cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def publish(repo, version, out, pq=True):
    args = ["python3", PUBLISH, "--repo", repo, "--ref", "main", "--version", version, "--key", os.path.join(WORK, "ed.key"),
            "--out", out, "--source-only", "--no-vendor"]
    if pq:
        args += ["--pq-key", os.path.join(WORK, "pq.key")]
    sh(*args)
    return json.load(open(os.path.join(out, "release.json")))


def row(n, version):
    return next((r for r in call(n, "code.status")["releases"] if r["version"] == version), None)


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    ed_pub = sh("python3", PUBLISH, "--new-key", os.path.join(WORK, "ed.key"))
    pq_pub = sh("python3", PUBLISH, "--new-pq-key", os.path.join(WORK, "pq.key"))
    check("an ML-DSA-65 public key is 1,952 bytes", len(bytes.fromhex(pq_pub)) == 1952)
    # A tiny repository of its own, so the release is small and its history has nothing for the leak scan.
    repo = os.path.join(WORK, "repo")
    os.makedirs(repo)
    sh("git", "init", "-q", "-b", "main", cwd=repo)
    open(os.path.join(repo, "README"), "w").write("test release\n")
    sh("git", "add", "README", cwd=repo)
    sh("git", "-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "test", cwd=repo)

    both = ["--code-key", ed_pub, "--code-pq-key", pq_pub]
    start("A", keys=both)
    start("B", peer="A", keys=both)
    start("C", peer="A", keys=["--code-key", ed_pub])
    ida = call("A", "status")["node_id"]
    for n in "BC":
        wait(f"{n} links to A", lambda: any(x.get("node") == ida and x.get("linked") for x in call(n, "mesh.overview")["arcades"]), 120)

    print("1. Signed both ways", flush=True)
    rel = publish(repo, "v9.0.1", os.path.join(WORK, "out1"))
    check("the release carries pq_sig (3,309 bytes)", len(bytes.fromhex(rel.get("pq_sig", ""))) == 3309)
    r = call("A", "code.add", **rel)
    check("A takes it", r.get("new") is True)
    check("A: pq_signed", (row("A", "v9.0.1") or {}).get("pq_signed") is True)
    check("B hears of it over the mesh, pq_sig and all", wait("B has it", lambda: (row("B", "v9.0.1") or {}).get("pq_signed") is True, 60))
    saved = [json.load(open(os.path.join(home("B"), "code", "releases", f))) for f in os.listdir(os.path.join(home("B"), "code", "releases"))]
    check("B keeps the pq_sig with the record", any(s.get("pq_sig") == rel["pq_sig"] for s in saved))
    time.sleep(10)
    check("C, which doesn't trust that ML-DSA key, refuses it", row("C", "v9.0.1") is None)

    print("2. A pq_sig with a bit flipped", flush=True)
    rel2 = publish(repo, "v9.0.2", os.path.join(WORK, "out2"))
    b = bytearray.fromhex(rel2["pq_sig"])
    b[50] ^= 1
    r = raw_call("A", "code.add", **dict(rel2, pq_sig=b.hex()))
    print("    code.add:", r.get("error"), flush=True)
    check("refused", not r.get("ok") and "post-quantum" in (r.get("error") or ""))
    check("and not kept", row("A", "v9.0.2") is None)

    print("3. ed25519 only (stage 1: no post-quantum signature required yet)", flush=True)
    rel3 = publish(repo, "v9.0.3", os.path.join(WORK, "out3"), pq=False)
    check("no pq_sig in it", "pq_sig" not in rel3)
    r = call("A", "code.add", **rel3)
    check("A takes it", r.get("new") is True and (row("A", "v9.0.3") or {}).get("pq_signed") is False)
    check("C takes it too", wait("C has it", lambda: row("C", "v9.0.3") is not None, 60))
    check("B too", wait("B has it", lambda: row("B", "v9.0.3") is not None, 60))

    print("4. Heard first without its pq_sig (as an older arcade passes it on), then with it", flush=True)
    rel4 = publish(repo, "v9.0.4", os.path.join(WORK, "out4"))
    stripped = {k: v for k, v in rel4.items() if k != "pq_sig"}
    check("taken without it", call("A", "code.add", **stripped).get("new") is True and (row("A", "v9.0.4") or {}).get("pq_signed") is False)
    r = call("A", "code.add", **rel4)
    check("the copy with its pq_sig replaces it", r.get("new") is True and (row("A", "v9.0.4") or {}).get("pq_signed") is True)
    check("the same again changes nothing", call("A", "code.add", **rel4).get("new") is False)
    check("nor does the stripped one now", call("A", "code.add", **stripped).get("new") is False and row("A", "v9.0.4")["pq_signed"] is True)

    for n in list(procs):
        stop(n)
    print("\nFAILED: " + "; ".join(fails) if fails else "\nall passed", flush=True)
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
