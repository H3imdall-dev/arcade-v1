# Building releases on our own hardware (future plan, 2026-11-19)

Status: **future plan, nothing built.** Not scheduled; start only when Martin says so.

Martin, 2026-11-19: "Eventually we are going to want to completely remove ourselves from GitHub so it would be nice if
we could start compiling the builds ourselves on their own hardware."

## Where we are

- **The source is already off GitHub.** The arcade-v1 repo is mirrored hourly to the ARCADE repo, `@strawberry/arcade-v1`.
- **Releases are already ours.** They're signed with Strawberry's release key (`scripts/code-publish.py`), published
  with `code.add` and installed from the network by every arcade.
- **Only compiling and tests still run on GitHub.** A tag starts CI: Linux x86_64 and aarch64, Windows x86_64 and macOS,
  about 30 min, 28 min of it Windows. The release script downloads those archives and checks their sha256.

## The plan, easiest first

1. **Linux, both architectures, on our machines.**
   - The GX10 builds linux-aarch64 natively.
   - linux-x86_64 is cross-compiled on the GX10, or built natively on the JB20B (slow Celeron).
   - Every arcade we run today is Linux.
2. **Windows: cross-compile on the GX10 first.**
   - Rust targets Windows from Linux. The hard parts are the C/C++ dependencies: mdbx-sys, and chiavdf with GMP.
   - If they build, Windows needs no Windows machine.
   - If not, use a Windows box we control (a small mini PC).
3. **Darrell's Windows PC as a checker, not the builder.**
   - Make builds reproducible: the same source gives byte-identical archives.
   - A second builder (Darrell's PC, later any operator) rebuilds each tag and compares hashes.
   - A machine we don't control never produces what Strawberry's key signs. It only confirms it.
4. **macOS needs Apple hardware** (Apple's license): a Mac mini we own. Until then macOS stays optional, as in CI today.
5. **Tests on our machines.** The test suites run on the builders before anything is signed.

## A release, when this is done

1. Tag on the ARCADE repo.
2. Our builders fetch the tag and compile each platform.
3. A second builder confirms the hashes.
4. The GX10 signs and publishes (`code-publish.py`, then `code.add`).

GitHub isn't involved.

## Open questions for Martin

- A Windows mini PC and a Mac mini: buy them, or keep Windows and macOS optional?
- Once Linux builds are ours: keep GitHub CI as a cross-check for a while, or switch it off?
- Later: let any operator build and attest releases over the mesh (an "attest" record beside the release)?
