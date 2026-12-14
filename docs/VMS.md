# VMs: rent and sell virtual machines over the mesh

Status: PLAN, nothing built. Martin 2026-12-14 asked for an app that lets people create a virtual machine and sell it
on the mesh. Decisions so far (Martin, 2026-12-14):

| question | decision |
|---|---|
| Internet from a rented VM | **The seller's choice, off by default.** Mesh access always. A seller may allow everything or only an approved list (package mirrors and the like); the offer shows which. |
| Which sellers | **Linux with KVM only.** No Windows, no macOS. ARM sellers sell ARM VMs, x86 sellers x86 VMs. |
| What runs inside | **Standard images by default** (Debian, Ubuntu, Alpine; x86 and ARM), checked by hash. **The buyer's own image as an option** that each seller may allow. |
| GPUs | **CPU only for now.** GPU work stays with the Models marketplace. |
| Prices | **Each seller sets their own.** |
| Ratings | **The same as the Models marketplace** (ratings.rs: buyers' daily records on chain, weighed by ARCADE verifiably paid). |
| Keeping data after a rental | **The seller sets how long** (24 h, 72 h, whatever they choose), shown on the offer. |
| Where the code lives | **Its own helper program in its own repo**, `@strawberry/arcade-vms`, plus a VMs app. |

The shape is the one the Models marketplace already uses (docs/MODELS-APP.md, docs/SVC.md): arcaded only carries the
mesh service channel, a helper program does the work, and an inscribed app page is the window.

## 1. The three parts

| part | what it is | holds |
|---|---|---|
| **arcaded** | the arcade, as now, plus one general addition (§2) | the `svc` channel and a long-lived two-way stream; nothing about VMs |
| **arcade-vms** | a helper program the user runs beside arcaded; own repo `@strawberry/arcade-vms` | the seller side (VMs, images, limits, credit, refunds, kept disks) and the buyer side (the SSH door, file copy, records) |
| **VMs app** | an inscribed page in the App Store, published by @strawberry | offers list, rent / top up / stop, a terminal, files, "Sell this machine" |

- A **buyer** who only wants a shell: the app alone is enough (the terminal runs in the page over the stream).
- A **buyer** who wants SSH, scp, VS Code remote and so on: runs arcade-vms for its local SSH door (§5).
- A **seller**: runs arcade-vms on a Linux machine with `/dev/kvm`.

## 2. What arcaded gains: a two-way stream (`svc.open`)

`svc.ask` is one request with a streamed answer, at most 20 minutes and 3 minutes between answers. A terminal or an SSH
session needs bytes both ways for hours. So, general and not about VMs:

- `svc.open {to, service, body}` (Local): opens a stream to a service at an arcade. The helper there gets
  `{"open": {id, from, who, tag, body}}` and answers `{"accept": {id}}` or `{"refuse": {id, why}}`.
- Both sides then write `{"data": {id, b64}}` and get the other side's the same way; `{"close": {id, why?}}` ends it.
  Flow control: at most 1 MiB in flight per stream, acknowledged per 256 KiB.
- Keepalive every 30 s; a stream with no keepalive for 90 s closes. No time limit otherwise.
- Same reach as `svc.ask` (public name, relay, UDP introduction) and the same grants (the asker's ARCADE address
  proved for this service).
- Page API: `arcade.svc.open(...)` behind the app door, a yes card once per window, as `ask`.
- Wire: new frames `o`, `d`, `c` under `sv`. Older arcades ignore them, so a seller or buyer on an older arcade
  simply shows "update to rent".

Estimated 300-400 lines in `svcmesh.rs`, with a closed test. This is the only change to arcaded, and the one release
of arcaded the plan needs.

## 3. The seller side (arcade-vms)

**Setup.** The helper runs as the seller's normal user, never as root. It needs read/write on `/dev/kvm` (the `kvm`
group). On many distributions that is already so; where it isn't, the app shows the one admin command and why. We
don't run it on anyone's machine.

**The VM.** Firecracker (x86_64 and aarch64, small, made for this) run under its jailer where possible, otherwise
Cloud Hypervisor; to be settled in step 3 by testing both on the GX10 and the JB20B. Each VM:
- fixed vCPUs, memory and disk, set by the size rented; cgroup limits on CPU, memory and disk I/O;
- a disk file under `~/.local/share/arcade-vms/disks/` (copy-on-write over the base image), counted against the
  seller's set total;
- no host files shared; no device passthrough.

**Network.** Every VM is on its own tap device in its own network namespace:
- **Mesh only (default):** the VM has no route out. The helper carries the buyer's streams to the VM's SSH port.
- **Internet on (the seller's choice):** NAT out through the seller's connection, with a rate cap the seller sets,
  never to the seller's home network (RFC 1918, link-local and the seller's own addresses refused), and, if the
  seller chose a list, only to those hosts. Outbound port 25 always closed.

**Offers.** The helper's `svc` offer (§2 of SVC.md) lists:
- the seller's sizes, each `{vcpus, mem_mb, disk_gb, price_per_hour}` in ARCADE; **the seller sets every price**;
- architecture (x86_64 / aarch64), CPU model, a benchmark score (§6);
- `internet`: `off`, `list` (with the hosts) or `on`; optional extra price per hour for it;
- `custom_images`: whether the buyer's own image is allowed;
- `keep_hours`: **how long the seller keeps a stopped VM's disk** before deleting it (the seller's choice);
- how many VMs are free now.

**Credit and billing.** As arcade-models: the buyer pays ARCADE to the seller's `pay_to` with a memo naming the buyer
(`svc.pay` / `svc.paid`, credited once in a block); credit is per buyer per seller. A running VM draws its size's
price per minute. Unused credit is refundable (the Models refund path). Books kept as arcade-models keeps them.

**When credit runs out:** the VM stops (powered off, not deleted) and its disk is kept for the seller's `keep_hours`.
A top-up within that time starts it again where it was. After that the disk is deleted. The same applies when the
buyer presses Stop. Delete now is always available to the buyer.

**Limits the seller sets:** how many VMs at once, total vCPUs, memory and disk given to VMs, internet rate cap.

## 4. Images

**Standard images (default).** Debian, Ubuntu LTS and Alpine, each for x86_64 and aarch64: a kernel and a root disk,
with SSH, cloud-init style first boot (the buyer's SSH key, hostname), and common tools. Each is published once on
ARCADE (a record naming its sha256, size and where to fetch it), signed by @strawberry. A seller's helper fetches
them from other sellers who hold them, many at once (the swarm way new arcades fetch blocks), and checks the hash
before first use. Buyers never upload these.

**The buyer's own image (if the seller allows it).** Sent over the stream as a **layer on top of a standard image**
(only what changed, compressed), or as a whole image when it isn't based on one. The seller keeps it for its
`keep_hours`, so renting again from the same seller sends only what changed since. A whole-image upload over a relay is
slow (about 1.5 MB/s; a 2 GB image is roughly 25 minutes); the app says so before it starts.

## 5. The buyer side

- **Rent:** pick an offer, a size and an image; the app tops up credit (a card, or within an allowance); the seller's
  helper starts the VM and answers when SSH is up.
- **Terminal in the app:** xterm.js in the page, over `arcade.svc.open` to the VM's SSH (the page carries an
  SSH client in wasm, or the seller's helper runs a small terminal relay inside the stream; to settle in step 5).
- **SSH door (with arcade-vms on the buyer's machine):** `ssh -p <port> 127.0.0.1` reaches the VM, so scp, rsync,
  VS Code remote and any SSH tool work. Ports on 127.0.0.1 only.
- **Files:** copy in and out over the stream (drag and drop in the app; scp with the door).
- **Stop / Delete / Top up / Refund** from the app.
- Each rental's record kept locally (seller, size, minutes, ARCADE spent, outages) for the ratings (§6).

## 6. Ratings (as the Models marketplace)

Same mechanism as arcade-models `ratings.rs`: at most once a day each buyer writes one app record (`a.record`, app
`vms`, kind `rating`) with what it measured the day before per seller, and its credit purchases from that seller
(txids) so readers weigh it by ARCADE verifiably paid. Weight, caps, self-rating exclusion and the 60-day window are
the same as for models.

What a buyer measures, per seller and day:
- `n` rentals, `ok` VMs that booted within 2 minutes, `fail` that didn't;
- `up`: share of paid minutes the VM was reachable;
- `bench`: a short CPU benchmark at boot (the same fixed test everywhere), against what the offer claimed;
- `lost`: credit taken for minutes the VM was down, and refunds.

Score (0-100): 50 x boot success + 30 x uptime + 20 x (measured benchmark / claimed, capped at 1). The app shows the
score, the number of raters, and the seller's measured benchmark beside the claim.

## 7. Safety, said plainly in the app

- **For buyers:** the seller's machine can read everything in a VM (memory and disk). Don't put secrets in a rented
  VM you wouldn't give the seller.
- **For sellers:** with internet on, what a buyer does online comes from your address. Off is the default; a host
  list is safer than everything. Port 25 is always shut, and your home network is never reachable.
- VMs never run as root on the host, share no host files, and get no devices.

## 8. Steps (each stops for Martin's OK)

1. **This plan** on the plans branch.
2. **arcaded: `svc.open`** (§2), closed test, merged into a release.
3. **arcade-vms seller side:** Firecracker or Cloud Hypervisor chosen by test on the GX10 and the JB20B; start / stop /
   limits / network modes; offers; credit, per-minute billing, kept disks and deletion after `keep_hours`.
4. **Images:** the standard six built and published; swarm fetch and hash check; the buyer's layer upload.
5. **Buyer side:** SSH door, file copy, the terminal path, records.
6. **VMs app** inscribed by @strawberry; ratings (§6).
7. **Closed test:** two arcades in network namespaces, one sells, one rents, every network mode checked from inside the
   VM (no route out by default; the list only; never the seller's LAN; port 25 shut).
8. **Live test:** the GX10 sells an ARM VM, the JB20B rents it over the mesh; then a relay path through Ashburn.

## 9. Open (to ask when the step needs it)

- Firecracker or Cloud Hypervisor (step 3, by test).
- The page terminal: SSH in wasm in the page, or a terminal relay in the seller's helper (step 5).
- Whether a seller's Delete of a kept disk before `keep_hours` is allowed (for example when the seller needs the
  space), with the buyer's remaining credit refunded.
- A minimum rental (for example 10 minutes) so very short rentals don't cost the seller more to start than they pay.
