#!/bin/sh
# Free space on the disk of the home folder, in GB.
set -- $(df -Pk "$HOME" | awk 'NR==2 {print int($4/1048576), int($2/1048576)}')
printf '{"text":"%s GB","value":%s,"sub":"liberi su %s GB"}\n' "$1" "$1" "$2"
