#!/bin/bash
# Lot 08-C-R2 Linux (WSL2) campaign driver.
# Usage: MM_SRC=/mnt/<drive>/<checkout> wsl-campaign.sh sync|qualify|ab|advisories|r2|r1|c08|inherited|risk|back
set -u
source "$HOME/.cargo/env"
SRC="${MM_SRC:?set MM_SRC to the Windows checkout path under /mnt}"
DST="$HOME/mm-08-c-r2"
EV=docs/benchmarks/08-c-r2-funding-account-security
WORK="$HOME/.cache/mm-08-c-r2"
# Scratch copies of mutants and A/B variants live under $HOME, never /tmp.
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
  qualify) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/qualify.py linux-wsl > $EV/linux-wsl/qualify-console.log 2>&1; echo "exit=$?" ;;
  ab) cd "$DST" && mkdir -p $EV/linux-wsl && python3 -B $EV/ab.py linux-wsl --rounds 5 > $EV/linux-wsl/ab-console.log 2>&1; echo "exit=$?" ;;
  advisories) cd "$DST" && mkdir -p $EV/linux-wsl "$WORK" && python3 -B $EV/rustsec/advisory_control.py "$WORK/advisory-control" $EV/linux-wsl/advisory-control.txt > $EV/linux-wsl/advisory-control-console.log 2>&1; echo "exit=$?" ;;
  r2) cd "$DST" && python3 -B $EV/mutate.py linux-wsl > $EV/linux-wsl/mutation-r2-console.log 2>&1; echo "exit=$?" ;;
  r1) cd "$DST" && python3 -B $EV/mutate.py linux-wsl --r1 > $EV/linux-wsl/mutation-r1-console.log 2>&1; echo "exit=$?" ;;
  c08) cd "$DST" && python3 -B $EV/mutate.py linux-wsl --c08 > $EV/linux-wsl/mutation-c08-console.log 2>&1; echo "exit=$?" ;;
  inherited) cd "$DST" && python3 -B $EV/mutate.py linux-wsl --inherited > $EV/linux-wsl/mutation-console.log 2>&1; echo "exit=$?" ;;
  risk) cd "$DST" && python3 -B $EV/mutate.py linux-wsl --risk > $EV/linux-wsl/mutation-risk-console.log 2>&1; echo "exit=$?" ;;
  back)
    rsync -a "$DST/$EV/linux-wsl/" "$SRC/$EV/linux-wsl/"
    if [ -d "$DST/$EV/probes/linux-wsl" ]; then
      mkdir -p "$SRC/$EV/probes" && rsync -a "$DST/$EV/probes/linux-wsl/" "$SRC/$EV/probes/linux-wsl/"
    fi
    ;;
esac
