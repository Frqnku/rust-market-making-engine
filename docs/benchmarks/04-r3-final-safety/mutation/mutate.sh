#!/usr/bin/env bash
# Usage: mutate.sh <repo> <scratch>
set -u
REPO=$1; S=$2
cd "$REPO"
OUT="$S/mutation-results.txt"; : > "$OUT"
while IFS='~' read -r id file from to what; do
  [ -z "$id" ] && continue
  cp "$S/pristine/$file" "$file"
  count=$(FROM="$from" perl -0ne 'my $b=chr(92); my $f=$ENV{FROM}; $f=~s/\Q$b\En/\n/g; my $n=()=/\Q$f\E/g; print $n' "$file")
  if [ "$count" != "1" ]; then echo "$id~$what~PATTERN-COUNT-$count~" >> "$OUT"; continue; fi
  FROM="$from" TO="$to" perl -0pi -e 'my $b=chr(92); my $f=$ENV{FROM}; my $t=$ENV{TO}; for ($f,$t){s/\Q$b\En/\n/g} s/\Q$f\E/$t/' "$file"
  if cmp -s "$S/pristine/$file" "$file"; then echo "$id~$what~NOT-APPLIED~" >> "$OUT"; continue; fi
  log="$S/mutant-$id.log"
  cargo test -p mm-engine --locked --lib --tests > "$log" 2>&1
  status=$?
  failed=$(grep -E "^test .* FAILED$" "$log" | sed -E 's/^test (.*) [.][.][.] FAILED$/\1/' | tr '\n' ' ')
  if grep -q "^error\[" "$log"; then verdict="COMPILE-ERROR"
  elif [ $status -ne 0 ]; then verdict="DETECTED"
  else verdict="SURVIVED"; fi
  echo "$id~$what~$verdict~$failed" >> "$OUT"
  cp "$S/pristine/$file" "$file"
done < "$S/mutants.txt"
echo DONE >> "$OUT"
