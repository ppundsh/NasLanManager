#!/usr/bin/env bash
# Runs each fuzz target for $1 seconds (default 60), two at a time; crashes land in artifacts/.
cd "$(dirname "$0")"
secs=${1:-60}
targets=(syslog smtp_session mail_convert snmp webhook dhcp nut nas tls_hello http_response update_manifest ipc_request ntp)
run() {
  RUSTC_BOOTSTRAP=1 cargo fuzz run "$1" -s none -O corpus/"$1" -- -max_total_time="$secs" -rss_limit_mb=2048 -max_len=8192 -timeout=10 >"logs/$1.log" 2>&1
  echo "$1: $(grep -E 'Done|crash|panicked|ERROR|deadly|timeout' "logs/$1.log" | grep -v '^INFO' | tail -1)"
}
mkdir -p logs
for ((i=0; i<${#targets[@]}; i+=2)); do
  run "${targets[i]}" & run "${targets[i+1]}" & wait
done
