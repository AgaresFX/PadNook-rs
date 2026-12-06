#!/bin/sh
# Time since the computer was started: 2g 3h 15m
if [ -r /proc/uptime ]; then
  s=$(cut -d. -f1 /proc/uptime)
else
  boot=$(sysctl -n kern.boottime | sed 's/.*sec = \([0-9]*\).*/\1/')
  s=$(( $(date +%s) - boot ))
fi
echo "$((s / 86400))g $((s % 86400 / 3600))h $((s % 3600 / 60))m"
