#!/usr/bin/env bash
# Lot 05 mutation campaign. Applies each mutant of mutants.txt (one exact,
# unique text replacement) to a scratch copy of the repository, runs the
# domain and engine tests, and records whether a test failed.
#
#   docs/benchmarks/05-pricing-market-making/mutation/mutate.sh <scratch-copy> <out-dir>
#
# <scratch-copy> is a copy of the repository (never the working tree);
# <out-dir> receives mutation-results.txt and one log per mutant.
set -u
REPO=$1; OUT_DIR=$2
HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$OUT_DIR/pristine"
OUT="$OUT_DIR/mutation-results.txt"; : > "$OUT"
cd "$REPO"
while IFS='~' read -r id file from to what; do
  [ -z "$id" ] && continue
  case "$id" in \#*) continue;; esac
  mkdir -p "$OUT_DIR/pristine/$(dirname "$file")"
  [ -f "$OUT_DIR/pristine/$file" ] || cp "$file" "$OUT_DIR/pristine/$file"
  cp "$OUT_DIR/pristine/$file" "$file"
  count=$(FROM="$from" perl -0ne 'my $b=chr(92); my $f=$ENV{FROM}; $f=~s/\Q$b\En/\n/g; my $n=()=/\Q$f\E/g; print $n' "$file")
  if [ "$count" != "1" ]; then echo "$id~$what~PATTERN-COUNT-$count~" >> "$OUT"; continue; fi
  FROM="$from" TO="$to" perl -0pi -e 'my $b=chr(92); my $f=$ENV{FROM}; my $t=$ENV{TO}; for ($f,$t){s/\Q$b\En/\n/g} s/\Q$f\E/$t/' "$file"
  if cmp -s "$OUT_DIR/pristine/$file" "$file"; then echo "$id~$what~NOT-APPLIED~" >> "$OUT"; continue; fi
  log="$OUT_DIR/mutant-$id.log"
  cargo test -p mm-domain -p mm-engine --locked --no-fail-fast --lib --tests > "$log" 2>&1
  status=$?
  failed=$(grep -E "^test .* FAILED$" "$log" | sed -E 's/^test (.*) [.][.][.] FAILED$/\1/' | tr '\n' ' ')
  if grep -q "^error\[" "$log"; then verdict="COMPILE-ERROR"
  elif [ $status -ne 0 ]; then verdict="DETECTED"
  else verdict="SURVIVED"; fi
  echo "$id~$what~$verdict~$failed" >> "$OUT"
  cp "$OUT_DIR/pristine/$file" "$file"
done < "$HERE/mutants.txt"
echo DONE >> "$OUT"
