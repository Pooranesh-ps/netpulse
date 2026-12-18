#!/bin/sh
# Resource measurement for a running netpulse-core on Linux.
# Usage: tests/linux/measure.sh <pid> <seconds>
# Prints RSS (current and peak), thread count, CPU time and % over the
# window, and bytes written to disk. Windows equivalent: scripts/measure-windows.ps1
set -eu
PID=$1; SECS=$2; TCK=$(getconf CLK_TCK)
cpu() { awk '{print $14+$15}' /proc/$PID/stat; }
c0=$(cpu); w0=$(awk '/^write_bytes/{print $2}' /proc/$PID/io 2>/dev/null || echo 0); t0=$(date +%s)
sleep "$SECS"
c1=$(cpu); w1=$(awk '/^write_bytes/{print $2}' /proc/$PID/io 2>/dev/null || echo 0); t1=$(date +%s)
rss=$(awk '/VmRSS/{print $2}' /proc/$PID/status); hwm=$(awk '/VmHWM/{print $2}' /proc/$PID/status)
thr=$(awk '/Threads/{print $2}' /proc/$PID/status)
awk -v c=$((c1-c0)) -v t=$TCK -v w=$((t1-t0)) -v rss=$rss -v hwm=$hwm -v thr=$thr -v wb=$((w1-w0)) 'BEGIN{
  printf "window %ds | RSS %.1f MB (peak %.1f MB) | threads %d | CPU %.2fs = %.3f%% of one core | disk writes %.1f KB\n",
         w, rss/1024, hwm/1024, thr, c/t, 100*c/t/w, wb/1024 }'
