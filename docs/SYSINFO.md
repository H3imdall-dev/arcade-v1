# Shared system info: what the network runs on

Martin, 2026-11-19: let each arcade report its hardware to the network, opt-in, so the network can show a real
figure for the machines behind it, not a guess. Today `mesh.overview` shows each arcade's version, address, chains
kept and sealed bytes, but nothing about the machine. A live check at arctest block ~2519 found 14 arcades on the
mesh, 15 storage holders, and 12.2 GB sealed (346 replicas, 117 segments). The hardware behind that had to be guessed.

## 1. The switch

- **`sysinfo.set {on}`** (Admin) and **`sysinfo.status`** (Read).
  - `sysinfo.status` shows whether sharing is on and the exact record this arcade would send, so the operator sees
    every field before it leaves.
- **Off by default** on every arcade, and kept in the arcade's settings across restarts and updates.
- **Desktop app:** a "Share system info" switch on the **Options tab** (`data-tab="options"`), default off. Right below
  the switch, the exact record that would be shared (the `sysinfo.status` preview, field by field), so people see it
  before they turn it on.
- **Martin's own machines** (GX10, JB20B, ThinkPad): ON or OFF by default is his choice (open question 1). An operator
  always turns it on by hand; no release turns it on.

## 2. What is shared

| Field | Value | Rounding |
|---|---|---|
| `cpu` | CPU model name | Cleaned: brand and model only, no stepping or microcode, at most 48 characters |
| `cores` | physical / logical | Exact |
| `ram_gb` | Total RAM | Nearest GB |
| `gpus` | Each GPU's model and VRAM | VRAM to the nearest GB; at most 8 GPUs |
| `disk_gb` | Total and free on the data volume | Nearest 10 GB (nearest 100 GB above 1 TB) |
| `os`, `arch` | e.g. `linux` / `aarch64` | |
| `version` | Arcade version | |
| `seal` | Measured sealing speed, core-seconds per GiB | 2 significant figures |

- **Seal speed** is measured from this arcade's own real Sloth seals (the last N segments it sealed for storage), not
  from a separate benchmark run. It is absent until the arcade has sealed at least 64 MiB. It is the only *measured*
  figure; everything else is *reported*.
- **Never shared:** hostname, user names, paths, serial numbers, MAC addresses, local or public IPs (the mesh already
  knows the address it dials; the record never adds one), and installed software beyond the Arcade version.
- **Where it comes from:**
  - Linux: `/proc/cpuinfo` and `/proc/meminfo`, `statvfs` on the home, and GPUs from `/sys/class/drm`. VRAM comes from
    `nvidia-smi --query-gpu=name,memory.total` when present, and is left out if it can't be read.
  - Windows and macOS: their own system calls. A field that can't be read is left out, never guessed.
  - GB10 / GX10 unified memory: report the GPU with `vram_gb` absent and `unified: true`. Its memory is already in
    `ram_gb`, so it is never counted twice.

## 3. How it travels

- **One small record per arcade:**
  - `{v:1, node, at, cpu, cores, ram_gb, gpus, disk_gb, os, arch, version, seal?}`
  - Signed with the arcade's mesh key, at most 1 KB.
- **Same gossip path as the chain-size reports** (`chain_announced` / the mesh announce in `meshsvc.rs`), with the
  same per-sender rate limits.
- **When it is sent:** once at start (after the first seal speed is known, or 10 min after start without one), when a
  rounded value changes, and about hourly.
- **Turning it off:** a signed `{v:1, node, at, off:true}` record goes out, and every arcade drops that arcade's
  machine at once.
- **Newest record per arcade wins.** A record is dropped after 24 h without a fresh one, or when its signature fails
  or its `at` is more than 10 min in the future.
- **Never written to any chain.** Nothing in it feeds consensus, weight, prize pools, storage pay or anything else
  that pays; the gossip path keeps it apart from those.

## 4. Reading it

- **`mesh.sysinfo`** (Public): the newest record of every arcade heard in the last 24 h, plus network totals:
  - arcades sharing / arcades heard;
  - cores, RAM, disk total and free, GPUs (count, plus VRAM where known);
  - the fastest, median and slowest seal speeds.
- **`mesh.overview`:** each arcade's row gains a short `machine` field when it shares.
- **Explorer read `arc_machines`:** the same data, for apps. The Storage app shows it beside each holder's proven
  sealed bytes.

## 5. Home tab: ping and machine per arcade

Martin: "before we used to have the ping listed with each arcade on the home tab; that would be nice if we could have
the ping and system info next to each node on the home tab."

- **Ping is back:** the round-trip time over the mesh link, in ms, beside each arcade in the Home tab's mesh list
  (`mesh.overview` / `meshview.rs`). It is taken from the link's own measured RTT (TCP link keepalive or UDP path RTT,
  `mesh.udp`). Check git history for when and why it was dropped from the Home tab, and don't bring back whatever
  caused that.
  - An arcade reached through a relay shows its relayed time, marked "relayed".
  - An arcade heard of but not linked shows "—".
- **Machine:** beside the ping, when that arcade shares, a short line from its record. For example: "8 cores · 32 GB ·
  RTX 4090 · 2.1 TB free · seals 0.9 core-h/GiB · reported".
  - An arcade with sharing off shows nothing there.
  - `mesh.overview` carries both as `ping_ms` (plus `ping_via: "link" | "relay"`) and `machine`.

## 6. Storage app: Machines

- **Network totals line:** "14 arcades, 9 sharing: N cores, N GB RAM, N TB disk (N TB free), N GPUs", with
  "reported" beside every figure except seal speed.
- **Per holder:** CPU, cores, RAM, GPUs and disk, beside what it has *proven*. For example: "reports 4 TB free, has
  proven 1.1 GB sealed".
- **No dollar values** anywhere (open question 2).

## 7. Trust

- Self-reported values are labeled **reported** wherever they appear. Only the seal speed is labeled **measured**.
- A record proves only that the arcade holding that mesh key said it. One machine running many arcades reports many
  times. Totals say "reported by N arcades", never "the network has".
- The data stays out of weights and pay for good, so lying about it gains nothing.

## 8. Privacy

- Opt-in, rounded, and nothing that identifies a person or a place.
- The mesh is public, and a detailed hardware list could help someone pick a machine to attack. That's why values are
  rounded, model names are cleaned, and an arcade's record stops spreading as soon as it switches off.
- The preview in `sysinfo.status` shows exactly what goes out.

## 9. Build and tests

- **Code:**
  - `sysinfo.rs`: gathering and rounding the values, plus the record.
  - The gossip kind added to the mesh announce path.
  - The commands above, the `mesh.overview` field and `arc_machines`.
  - The Options-tab switch with its preview, and the Home tab's ping and machine line, in the desktop app.
  - The Storage app's Machines view, released as a separate app update.
- **Unit tests:**
  - rounding;
  - cleaning the CPU name, including a model string that carries a serial;
  - the record never holds a hostname, path or IP (a fuzz over the gathered fields);
  - the size limit;
  - newest-wins, the 24 h expiry and the future-`at` check;
  - an off record drops the machine;
  - a bad signature is dropped.
- **Closed-net test:**
  - A shares and C doesn't.
  - B's `mesh.sysinfo` shows A's machine and counts 1 of 2 sharing.
  - A switches off, and B drops A at once.
  - B's `mesh.overview` has a `ping_ms` for A (linked) and a `machine` only while A shares.
- **Release:** ordinary, at the next release after it's merged. All arcades stay OFF until their operators switch on.

## 10. Open questions for Martin

1. Should the switch be ON by default on your own machines (GX10, JB20B, ThinkPad)? Each is still one command, and no
   release turns it on.
2. Should a dollar estimate ever be shown? Proposed: no. The network shows hardware, and people estimate value.
3. Should switching it on earn anything? Proposed: no. Pay stays tied to proven storage and service.
