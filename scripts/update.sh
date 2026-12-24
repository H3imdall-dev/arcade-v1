#!/usr/bin/env bash
# Arcade V1.0 updater for Linux: installs the newest release over the one you have.
#
#   curl -fsSL https://raw.githubusercontent.com/martinseeger2002/arcade-v1/main/scripts/update.sh | bash
#
# The arcade you have does the update itself, the same as `arcade call update.now`: it takes the newest release from the
# other arcades and installs it only when it is signed by the release key built into it (docs/RELEASE-KEY.md), the
# archive is the one the signed record names, and the version isn't older. That command needs nothing from the web.
#
# ARCADE_FROM_GITHUB=1 (or ARCADE_BRANCH=<branch>) downloads the newest release from GitHub and runs its installer
# instead. That checks the archive only against a checksum from the same place, not against the release key. It is for an
# arcade that can't start or can't update itself. Options after `bash -s --` go to that installer (install-linux.sh).
#
# Your wallet, its 12 words, your @handle, messages and chains are kept either way: only the programs (arcaded, arcade,
# the app) and, from GitHub, the service file are replaced.
set -euo pipefail

BIN="$HOME/.local/bin"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
HOME_DIR="${ARCADE_HOME:-$DATA/arcade}"
OWNER_REPO="${ARCADE_GITHUB:-martinseeger2002/arcade-v1}"
BRANCH="${ARCADE_BRANCH:-main}"

say() { printf '\033[1m%s\033[0m\n' "$*"; }

if [ ! -x "$BIN/arcaded" ]; then
  echo "Arcade V1.0 isn't installed here yet. Install it with:" >&2
  echo "  curl -fsSL https://raw.githubusercontent.com/$OWNER_REPO/$BRANCH/scripts/install.sh | bash" >&2
  exit 1
fi

if [ "${ARCADE_FROM_GITHUB:-0}" != 1 ] && [ -z "${ARCADE_BRANCH:-}" ]; then
  if [ "$#" -gt 0 ]; then
    echo "Options are for the installer from GitHub: run this with ARCADE_FROM_GITHUB=1 to use them." >&2
    exit 1
  fi
  if said="$("$BIN/arcade" call update.now 2>&1)"; then
    say "The newest release passed the arcade's checks and is being installed. The arcade restarts itself when it is ready."
    echo "  see how it goes:  arcade call update.status"
    echo "If the app was open, close it and open Arcade V1.0 again afterwards to load the new version."
    exit 0
  fi
  case "$said" in
    *"is the newest release"*) say "Nothing to do: $(printf '%s' "$said" | sed 's/^error: //' | tail -1)"; exit 0 ;;
  esac
  printf '%s\n' "$said" >&2
  echo "The arcade didn't update itself, and nothing was changed. If it isn't running, start it (systemctl --user start arcaded)" >&2
  echo "and run this again. To install from GitHub instead, without the release key's check, set ARCADE_FROM_GITHUB=1." >&2
  exit 1
fi

newest="$(curl -fsSL "https://api.github.com/repos/$OWNER_REPO/releases/latest" 2>/dev/null | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1 || true)"
say "Updating Arcade V1.0${newest:+ to $newest} from GitHub. Your wallet and data in $HOME_DIR stay as they are."
echo "This checks the download's checksum, not the release key's signature."
# The installer comes from the release being installed, not from whatever is on the branch today.
# ARCADE_BRANCH set by hand still takes the installer (and a source build) from that branch.
if [ -n "${ARCADE_BRANCH:-}" ] || [ -z "$newest" ]; then ref="$BRANCH"; else ref="$newest"; fi
curl -fsSL "https://raw.githubusercontent.com/$OWNER_REPO/$ref/scripts/install.sh" | ARCADE_NO_OPEN=1 bash -s -- "$@"
say "Updated. If the app was open, close it and open Arcade V1.0 again to load the new version."
