#!/bin/bash
# Lot 08-C-R1 Linux (WSL2) campaign driver.
# Usage: MM_SRC=/mnt/<drive>/<checkout> wsl-campaign.sh sync|qualify|bench|mutate|c08|inherited|risk|back
set -u
source "$HOME/.cargo/env"
SRC="${MM_SRC:?set MM_SRC to the Windows checkout path under /mnt}"
DST="$HOME/mm-08-c-r1"
EV=docs/benchmarks/08-c-r1-active-account-observation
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
  bench) cd "$DST" && python3 -B $EV/qualify.py linux-wsl --benchmarks > $EV/linux-wsl/benchmarks-console.log 2>&1; echo "exit=$?" ;;
  mutate) cd "$DST" && python3 -B $EV/mutate.py linux-wsl > $EV/linux-wsl/mutation-r1-console.log 2>&1; echo "exit=$?" ;;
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
