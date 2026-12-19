#!/bin/sh
# Car test of the generic backend (no ECU files). Read only: never clears.
# Runs OBD-II (supported PIDs, one snapshot, fault codes, masked VIN), a short
# live run, a scan of all module addresses, and the fault memory (service 18)
# of every module that answered. Output and telegram logs go to
# ./car-logs/generic-<time>/ (git ignores car-logs/).
# usage: tools/generic_car_test.sh [port]
# Without port: the first FTDI cable found (like tools/car_test.sh).
set -u
port=${1:-}
if [ -z "$port" ]; then
    for d in /sys/bus/usb-serial/devices/*; do
        [ "$(basename "$(readlink -f "$d/driver")")" = ftdi_sio ] || continue
        port=/dev/$(basename "$d")
        break
    done
fi
if [ -z "$port" ] || [ ! -e "$port" ]; then
    echo "No cable found. Plug it in, or pass the port: tools/generic_car_test.sh /dev/ttyUSB1"
    exit 1
fi
echo "Cable: $port"
out=car-logs/generic-$(date +%Y%m%d-%H%M%S)
mkdir -p "$out"
cargo build --release -q -p generic --example probe || exit 1
bin=target/release/examples/probe

# run <name> <seconds> <probe args...>: output to $out/<name>.txt, telegrams to $out/<name>.tlog
run() {
    name=$1
    limit=$2
    shift 2
    echo "== $name"
    timeout "$limit" "$bin" --port "$port" --tlog "$out/$name.tlog" "$@" >"$out/$name.txt" 2>&1
    echo "   exit $?, $(grep -c . "$out/$name.txt") lines"
}

run obd2 120 obd2
grep -m3 -E "ECU .* answered|Supported PIDs|Stored faults|Failed|no answer" "$out/obd2.txt" | sed 's/^/   /'
run live 60 live --count 5

# 254 addresses, about 3 to 5 minutes when nothing answers.
run scan 900 scan
modules=$(grep -E '^[0-9A-F]{2}: started' "$out/scan.txt" | cut -c1-2)
echo "   modules that started: ${modules:-none}"

for m in $modules; do
    run "faults-$m" 120 faults "$m"
    run "faults-$m-status00" 120 faults "$m" --status 00
done

tar czf "$out.tar.gz" "$out"
echo "Done. Send this file: $out.tar.gz"
echo "The telegram logs (.tlog) and the identification bytes can contain the VIN. Send them privately."
