#!/usr/bin/env bash
# Runs a command and, if it fails, shows the end of its output on the run's
# summary page. Usage: run.sh "Title" command args...
set -uo pipefail
title=$1
shift
log=$(mktemp)
"$@" 2>&1 | tee "$log"
code=${PIPESTATUS[0]}
if [ "$code" -ne 0 ]; then
  text=$(sed 's/\x1b\[[0-9;]*m//g' "$log" | tr -d '\r' |
    grep -vE '^ *(Compiling|Checking|Downloaded|Downloading|Updating|Locking|Adding|Fresh) ' |
    tail -c 30000)
  text=${text//'%'/'%25'}
  echo "::error title=$title::${text//$'\n'/'%0A'}"
fi
exit "$code"
