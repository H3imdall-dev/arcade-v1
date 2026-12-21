#!/usr/bin/env python3
"""A browser user's first ARCADE (arcfaucet::light_ask / pay_light_gift) on a closed ARCADE chain of two arcades.

A writes the chain; B runs its own copy, linked to A, and gets ARCADE from A, so both can pay. A browser with no
@handle links to B and asks (`lc q {do: "faucet", address}`).
- Asked: B signs and spreads it; asked again at once it isn't spread again. A hears it.
- 1 ARCADE arrives, in two coins, once: with two payers able to pay, only one does.
- An address that had ARCADE before is told "used" and nobody pays it.
- With welcomes off on both arcades nobody pays; turned on at A, A pays.
- A bad address is refused.

TESTS is arcaded's test program (cargo test -p arcaded --no-run), which plays the browser.
Run inside: unshare -Urn sh -c "ip link set lo up; python3 lightfaucetnet.py ARCADED WORKDIR TESTS"
"""
import hashlib, json, os, random, shutil, socket, subprocess, sys, time

EXE, WORK, TESTS = sys.argv[1:4]
PORTS = {"A": (18941, 18951), "B": (18942, 18952)}
ARC = 100_000_000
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


def browser(address):
    out = subprocess.run([TESTS, "--ignored", "--nocapture", "--exact", "lightsvc::tests::a_browser_asks_for_its_first_arcade_for_a_net_test"],
                         env={**os.environ, "LIGHT_ADDR": f"127.0.0.1:{PORTS['B'][1]}", "LIGHT_FAUCET": address}, capture_output=True, text=True, timeout=120).stdout
    line = next(l for l in out.splitlines() if "answer " in l)
    return json.loads(line[line.index("answer ") + 7:])


def balance(n, address):
    """What `address` holds as arcade n's own copy sees it (the pool counted), from its coins."""
    r = call(n, "explorer.address", chain="arctest", address=address)
    b = r.get("balance")
    if isinstance(b, dict):
        return int(b.get("total", b.get("confirmed", 0)) or 0) + int(b.get("unconfirmed", 0) or 0)
    return int(b or 0)


def new_addr(rng):
    return b58check(0x53, rng.randbytes(20))


def light(n):
    return call(n, "faucet.arc_status")["light_faucet"]


def main():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    fails = []
    rng = random.Random(21)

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
    call("B", "wallet.create")
    b_arc = b58check(0x53, b58decode(call("B", "start.status")["address"]))

    print("1. A writes until it can spend, and gives B 5 ARCADE (so both can pay)")
    if not wait("A can pay", lambda: call("A", "wallet.send", chain="arctest", to=b_arc, amount=5 * ARC) is not None, 1500, show=lambda: f"height A {h()}"):
        return 1
    call("A", "wallet.send", chain="arctest", to=b_arc, amount=5 * ARC, send=True)
    wait("B has the chain", lambda: h("B") >= h("A") - 1, 300)
    check("B holds 5 ARCADE or more", wait("B's coins", lambda: balance("B", b_arc) >= 5 * ARC, 300, show=lambda: f"B holds {balance('B', b_arc)}"))
    first_a, first_b = light("A"), light("B")
    print("    A:", first_a, "\n    B:", first_b)
    check("browser gifts are off at both (the default)", first_a["on"] is False and first_b["on"] is False)
    for n in "AB":
        r = call(n, "faucet.welcome_set", light=True)
        check(f"{n}: browser gifts on, 10 a day unless set", r["light"] is True and r["light_cap"] == 10)
    try:
        call("A", "faucet.welcome_set", light_cap=0)
        check("light_cap 0 refused", False)
    except RuntimeError:
        check("light_cap 0 refused", True)

    print("2. a browser with no @handle asks B for its first ARCADE")
    x = new_addr(rng)
    r = browser(x)
    print("   ", r)
    check("answered without an @handle: asked", r.get("state") == "asked" and r.get("gift") == ARC)
    r2 = browser(x)
    check("asked again at once: still asked, not spread again (same time)", r2.get("state") == "asked" and r2.get("at") == r.get("at"))
    check("A heard the ask", wait("A hears it", lambda: any(a["address"] == x for a in light("A")["asks"]), 60))

    print("3. 1 ARCADE arrives, once")
    states = []
    def arrived():
        s = browser(x)
        if not states or states[-1] != s.get("state"):
            states.append(s.get("state"))
            print("    browser sees:", s)
        return s.get("state") == "arrived"
    check("the browser is told it arrived", wait("it arrives", arrived, 300))
    check("the browser saw it on its way first (sending) or straight away arrived", states[-1] == "arrived")
    time.sleep(90)  # both payers' delays (under 60 s) and then some: a second payer would have paid by now
    bx = balance("B", x)
    check(f"it holds exactly 1 ARCADE ({bx})", bx == ARC)
    paid = light("A")["paid_today"] + light("B")["paid_today"]
    check(f"one arcade paid it, not both ({paid} payments)", paid == 1)
    hist = call("B", "explorer.address", chain="arctest", address=x)
    print("    address:", json.dumps(hist)[:400])

    print("4. an address that had ARCADE before gets none")
    y = new_addr(rng)
    call("A", "wallet.send", chain="arctest", to=y, amount=ARC // 5, send=True)
    wait("y's coins", lambda: balance("B", y) == ARC // 5, 120)
    r = browser(y)
    print("   ", r)
    check("told it is used", r.get("state") == "used")
    time.sleep(75)
    check("nobody paid it", balance("B", y) == ARC // 5)

    print("5. browser gifts off at both: nobody pays; on at A: A pays")
    for n in "AB":
        call(n, "faucet.welcome_set", light=False)
    z = new_addr(rng)
    check("asked", browser(z).get("state") == "asked")
    time.sleep(90)
    check("nobody paid it with browser gifts off", balance("B", z) == 0 and browser(z).get("state") in ("asked",))
    paid_a = light("A")["paid_today"]
    call("A", "faucet.welcome_set", light=True)
    check("on at A: it arrives", wait("z arrives", lambda: browser(z).get("state") == "arrived", 200))
    check("A paid it", light("A")["paid_today"] == paid_a + 1)

    print("6. a bad address")
    r = browser("not-an-address")
    print("   ", r)
    check("refused", "err" in r)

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
