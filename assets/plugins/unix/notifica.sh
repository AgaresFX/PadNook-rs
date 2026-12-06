#!/bin/sh
# $1 = titolo, $2 = messaggio
if command -v osascript >/dev/null 2>&1; then
  osascript -e 'on run argv' -e 'display notification (item 2 of argv) with title (item 1 of argv)' -e 'end run' "$1" "$2"
else
  notify-send "$1" "$2"
fi
