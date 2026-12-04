#!/usr/bin/env python3
"""Work stamps (stamping.rs, rules version 8, docs/ARCADECHAIN.md §14.27) on a closed local ARCADE chain, A writing, B linked.

- Rules version 8 from block 3; a 2-second block time starts every lane at about 2^10 hashes.
- B mines SHA-256d stamps on its CPU (stamps.mine): they travel the mesh and go into A's blocks.
- A mines RandomX stamps on its CPU.
- A runs a stratum server; a stratum client in this script (what an ASIC's firmware does: subscribe, authorize with an
  ARCADE address, take the job, build the coinbase and header, hash with Scrypt, submit) mines the Scrypt lane, paid to a
  third address.
- At the epoch's end (block 100) each lane's pot goes to its stamps' addresses, paid at their turns (audit period 120):
  B's address and the stratum miner's address get coinbase coins on the chain.
- Bad input refused; the miner's setting survives a restart; on: false stops it.
Run inside: unshare -Urn sh -c "ip link set lo up; python3 stampnet.py ARCADED WORKDIR" """
import hashlib, json, os, shutil, socket, subprocess, sys, time

EXE, WORK = sys.argv[1:3]
PORTS = {"A": (18781, 18791), "B": (18782, 18792)}
SCRYPT_PORT, SHA_PORT = 13333, 13334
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


def refused(n, cmd, **p):
    try:
        call(n, cmd, **p)
        return False
    except RuntimeError as e:
        print("    refused:", e)
        return True


def start(n, peer=None, settings=None):
    http, mesh = PORTS[n]
    args = ["nice", "-n", "19", EXE, "--home", home(n), "--http-port", str(http), "--mesh-port", str(mesh), "--stun-port", "0", "--no-seeds"]
    if peer:
        args += ["--mesh-peer", f"127.0.0.1:{PORTS[peer][1]}"]
    if settings:
        args += ["--arc-local", settings]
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
            print("   ", what, ":", e)
        time.sleep(1)
    print(f"  timed out: {what}", flush=True)
    return False


def height(n):
    return call(n, "arc.status")["height"]


def lane(n, name):
    return next(l for l in call(n, "stamps.info")["lanes"] if l["lane"] == name)


def arc_coins(n, address):
    """An address's ARCADE balance as the Explorer shows it (coinbase coins count, mature or not)."""
    r = call(n, "explorer.address", chain="arctest", address=address, history_limit=1, inscriptions=False)
    b = r.get("balance", 0)
    if isinstance(b, dict):
        b = b.get("confirmed", b.get("total", 0))
    return int(b or 0)


def sha256d(b):
    return hashlib.sha256(hashlib.sha256(b).digest()).digest()


class Stratum:
    """A stratum v1 client as ASIC firmware is one (cgminer's conventions), hashing Scrypt itself."""

    def __init__(self, port):
        self.s = socket.create_connection(("127.0.0.1", port), timeout=30)
        self.f = self.s.makefile("r")
        self.n, self.job, self.diff, self.answers = 0, None, 1.0, {}

    def send(self, method, params):
        self.n += 1
        self.s.sendall((json.dumps({"id": self.n, "method": method, "params": params}) + "\n").encode())
        return self.n

    def read_until(self, want_id=None, secs=30):
        end = time.time() + secs
        while time.time() < end:
            line = self.f.readline()
            if not line:
                raise RuntimeError("stratum closed")
            m = json.loads(line)
            if m.get("method") == "mining.set_difficulty":
                self.diff = m["params"][0]
            elif m.get("method") == "mining.notify":
                self.job = m["params"]
            elif m.get("id") is not None:
                self.answers[m["id"]] = m
                if m["id"] == want_id:
                    return m
            if want_id is None and self.job:
                return None
        raise RuntimeError("stratum: no answer")

    def mine_one(self, en1, user):
        job_id, prevhash, coinb1, coinb2, branch, version, nbits, ntime, _ = self.job
        prev = b"".join(bytes.fromhex(prevhash)[i:i + 4][::-1] for i in range(0, 32, 4))
        target = (0xFFFF << 224) // max(self.diff, 1e-12)
        target = int(target)
        for e2 in range(1 << 16):
            en2 = e2.to_bytes(4, "big")
            root = sha256d(bytes.fromhex(coinb1) + en1 + en2 + bytes.fromhex(coinb2))
            for b in branch:
                root = sha256d(root + bytes.fromhex(b))
            head = int(version, 16).to_bytes(4, "little") + prev + root + int(ntime, 16).to_bytes(4, "little") + int(nbits, 16).to_bytes(4, "little")
            for nonce in range(1 << 14):
                h = head + nonce.to_bytes(4, "little")
                d = hashlib.scrypt(h, salt=h, n=1024, r=1, p=1, dklen=32)
                if int.from_bytes(d, "little") <= target:
                    i = self.send("mining.submit", [user, job_id, en2.hex(), ntime, f"{nonce:08x}"])
                    return self.read_until(i)
        return None


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    start("A")
    ida = call("A", "status")["node_id"]
    call("A", "wallet.create")
    a_arc = b58check(0x53, b58decode(call("A", "start.status")["address"]))
    stop("A")
    settings = {"net": "arctest", "genesis": {"time": int(time.time()) - 5, "closed_list": "01" * 32, "final_list": "02" * 32, "beacon_1": "03" * 32,
                "beacon_2": "04" * 32, "difficulty": "1099511627776"}, "holders": [{"key": ida, "bytes": 1 << 30, "pay": a_arc}],
                "steps_per_second": 1_000_000, "block_seconds": 2, "segment_bytes": 4096, "audit_period": 120, "rules": [[3, 0], [8, 3]]}
    sp = os.path.join(WORK, "settings.json")
    json.dump(settings, open(sp, "w"))
    start("A", settings=sp)
    call("A", "chains.add", key="arctest")
    start("B", peer="A", settings=sp)
    call("B", "wallet.create")
    call("B", "chains.add", key="arctest")
    b_arc = b58check(0x53, b58decode(call("B", "start.status")["address"]))
    asic_arc = b58check(0x53, bytes(range(20)))
    check("A writes past block 5", wait("A's blocks", lambda: height("A") >= 5, 180))
    check("B follows A", wait("B's copy", lambda: height("B") >= height("A") - 2 >= 5, 120))

    print("1. the stamps are open from block 3")
    info = call("A", "stamps.info")
    print("    A stamps.info:", json.dumps({k: info[k] for k in ("open", "from", "height", "reward_per_lane_per_block")}))
    check("open, from block 3", info["open"] is True and info["from"] == 3)
    check("each lane starts at about 2^10 hashes", all(abs(l["hashes_per_stamp"] - 1024) < 2 for l in info["lanes"]))

    print("2. bad input")
    check("an unknown lane", refused("B", "stamps.mine", lane="x11"))
    check("another network's address", refused("B", "stamps.mine", lane="sha256d", address=b58check(0x17, bytes(20))))
    check("one port for two lanes", refused("A", "stamps.stratum", scrypt_port=SCRYPT_PORT, sha256d_port=SCRYPT_PORT))
    check("a port under 1024", refused("A", "stamps.stratum", scrypt_port=80))

    print("3. B mines SHA-256d, A mines RandomX, a stratum miner mines Scrypt on A")
    r = call("B", "stamps.mine", lane="sha256d", threads=1, address=b_arc)
    check("B's miner runs", r["miner"]["lane"] == "sha256d" and r["miner"]["address"] == b_arc)
    call("A", "stamps.mine", lane="randomx", threads=1)
    r = call("A", "stamps.stratum", scrypt_port=SCRYPT_PORT, sha256d_port=SHA_PORT)
    check("A's stratum server listens", r["stratum"]["scrypt_port"] == SCRYPT_PORT)
    st = Stratum(SCRYPT_PORT)
    i = st.send("mining.subscribe", ["stampnet/1"])
    sub = st.read_until(i)
    en1 = bytes.fromhex(sub["result"][1])
    i = st.send("mining.authorize", ["notanaddress.rig1", "x"])
    check("a user name that isn't an ARCADE address is refused", st.read_until(i)["result"] is False)
    i = st.send("mining.authorize", [asic_arc + ".rig1", "x"])
    check("an ARCADE address logs in", st.read_until(i)["result"] is True)
    st.read_until(None)
    check("a job comes, on A's tip, paying the stratum miner",
          st.job is not None and bytes.fromhex(st.job[2])[9:30] == bytes([0x53]) + bytes(range(20)))
    print(f"    share difficulty {st.diff}")
    accepted = 0
    for _ in range(6):
        a = st.mine_one(en1, asic_arc + ".rig1")
        accepted += bool(a and a.get("result") is True)
        try:
            st.read_until(None, 2)
        except Exception:
            pass
    check("Scrypt shares accepted", accepted >= 4)
    check("the stratum stamps went in", wait("scrypt stamps", lambda: lane("A", "scrypt")["stamps_this_epoch"] > 0, 120))
    check("B's SHA-256d stamps went into A's blocks", wait("sha stamps", lambda: lane("A", "sha256d")["stamps_this_epoch"] > 0, 120))
    check("A's RandomX stamps went in", wait("randomx stamps", lambda: lane("A", "randomx")["stamps_this_epoch"] > 0, 180))
    for l in call("A", "stamps.info")["lanes"]:
        print(f"    {l['lane']}: {l['stamps_this_epoch']} this epoch, pot {l['pot']}, waiting {l['waiting']}")

    print("4. restart keeps the miner; stopping stops it")
    stop("B")
    start("B", peer="A", settings=sp)
    r = call("B", "stamps.info")
    check("B's miner is back after a restart", r["miner"] is not None and r["miner"]["lane"] == "sha256d")
    st2 = Stratum(SCRYPT_PORT)

    print("5. the epoch's end pays the lanes, at each address's turn")
    print(f"    height {height('A')}: waiting for block 100 and the turns after it (audit period 120)")
    check("the epoch ends", wait("block 101", lambda: height("A") >= 101, 400))
    check("the tallies start over", wait("new epoch", lambda: lane("A", "scrypt")["stamps_this_epoch"] < 50, 30))
    earned = lambda a: call("A", "stamps.info", address=a)["earned"]
    e_b, e_asic = earned(b_arc), earned(asic_arc)
    print("    earned at the epoch's end:", json.dumps(e_b), json.dumps(e_asic))
    check("B's SHA-256d stamps earned their lane's share", wait("B accrued", lambda: earned(b_arc)["accrued"] > 0 or arc_coins("A", b_arc) > 0, 60))
    check("the stratum miner's Scrypt stamps earned theirs", earned(asic_arc)["accrued"] > 0 or arc_coins("A", asic_arc) > 0)
    # Paid at its turn: the coinbase of that block pays it all (the chain checks the coinbase), and nothing is left accrued.
    check("B is paid at its turn", wait("B paid", lambda: earned(b_arc)["accrued"] == 0, 300))
    check("the stratum miner is paid at its turn", wait("stratum paid", lambda: earned(asic_arc)["accrued"] == 0, 300))
    print(f"    B's address on A's Explorer: {arc_coins('A', b_arc) / 1e8} ARCADE; the stratum miner's: {arc_coins('A', asic_arc) / 1e8}")
    st2.s.close()
    st.s.close()
    r = call("B", "stamps.mine", on=False)
    check("on: false stops B's miner", r["miner"] is None and r["saved"]["mine"] is None)
    r = call("A", "stamps.stratum", on=False)
    check("on: false stops A's stratum server", r["stratum"] is None)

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
