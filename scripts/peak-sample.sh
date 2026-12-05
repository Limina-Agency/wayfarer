#!/usr/bin/env bash
# peak-sample.sh OUT NAME: until killed, every 2 s, sums the resident memory
# of the processes named NAME (pgrep -x), anonymous and file-backed apart,
# and writes the peaks so far to OUT as shell variables in KiB. Every 10 s
# it also appends "seconds anon_mib file_mib" to OUT.series.
out=$1 name=$2
anon=0 file=0 total=0
start=$(date +%s) tick=0
: > "$out.series"
while true; do
  a=0 f=0
  for pid in $(pgrep -x "$name"); do
    read -r ra rf < <(awk '/^RssAnon/ {a=$2} /^RssFile/ {f=$2} END {print a+0, f+0}' "/proc/$pid/status" 2>/dev/null || echo "0 0")
    a=$((a + ${ra:-0})) f=$((f + ${rf:-0}))
  done
  [ $a -gt $anon ] && anon=$a
  [ $f -gt $file ] && file=$f
  [ $((a + f)) -gt $total ] && total=$((a + f))
  echo "peak_anon_kib=$anon peak_file_kib=$file peak_total_kib=$total" > "$out"
  if [ $((tick % 5)) -eq 0 ]; then
    echo "$(( $(date +%s) - start )) $((a / 1024)) $((f / 1024))" >> "$out.series"
  fi
  tick=$((tick + 1))
  sleep 2
done
