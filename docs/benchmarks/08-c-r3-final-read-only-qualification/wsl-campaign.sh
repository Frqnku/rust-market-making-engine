#!/bin/bash
# Lot 08-C-R3 Linux (WSL2) campaign driver.
# Usage: MM_SRC=/mnt/<drive>/<checkout> wsl-campaign.sh sync|srcdiff|qualify|r3|r1|r2|c08|back
set -u
source "$HOME/.cargo/env"
SRC="${MM_SRC:?set MM_SRC to the Windows checkout path under /mnt}"
DST="$HOME/mm-08-c-r3"
EV=docs/benchmarks/08-c-r3-final-read-only-qualification
WORK="$HOME/.cache/mm-08-c-r3"
# Scratch copies of mutants live under $HOME, never /tmp.
export TMPDIR="$WORK/tmp"
mkdir -p "$TMPDIR"
cd "$HOME"
case "$1" in
  sync)
    mkdir -p "$DST"
    rsync -a --delete --exclude target --exclude .git --exclude '__pycache__' \
      --exclude "$EV/windows-msvc" --exclude "$EV/linux-wsl" \
      --exclude "$EV/probes/windows-msvc" --exclude "$EV/probes/linux-wsl" "$SRC/" "$DST/"
    df -h / "$HOME" | tail -1
    ;;
  srcdiff)
    # Identical sources on both platforms: crates, manifests and toolchain.
    for item in crates Cargo.toml Cargo.lock rust-toolchain.toml; do
      diff -r -q "$SRC/$item" "$DST/$item" -x target > /dev/null && echo "IDENTICAL $item" || echo "DIFFERENT $item"
    done
    ;;
  qualify) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/qualify.py linux-wsl > $EV/linux-wsl/qualify-console.log 2>&1; echo "exit=$?" ;;
  r3) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/mutate.py linux-wsl > $EV/linux-wsl/mutation-r3-console.log 2>&1; echo "exit=$?" ;;
  r1) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/mutate.py linux-wsl --r1 > $EV/linux-wsl/mutation-r1-console.log 2>&1; echo "exit=$?" ;;
  r2) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/mutate.py linux-wsl --r2 > $EV/linux-wsl/mutation-r2-console.log 2>&1; echo "exit=$?" ;;
  c08) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/mutate.py linux-wsl --c08 > $EV/linux-wsl/mutation-c08-console.log 2>&1; echo "exit=$?" ;;
  back)
    rsync -a "$DST/$EV/linux-wsl/" "$SRC/$EV/linux-wsl/"
    if [ -d "$DST/$EV/probes/linux-wsl" ]; then
      mkdir -p "$SRC/$EV/probes" && rsync -a "$DST/$EV/probes/linux-wsl/" "$SRC/$EV/probes/linux-wsl/"
    fi
    ;;
esac
