#!/usr/bin/env bash
# Checks that two nodes find each other, even when the network comes and goes or
# their names change, and that they hear when the other is unplugged.
#
#   cargo build && scripts/check-discovery.sh
#
# It makes two machines inside this one, joined by a cable. They are private
# namespaces: no administrator is needed, and the real network does not change.
# Like every node, these two need Docker and the torch image.
set -euo pipefail

mulo=${MULO:-$(dirname "$0")/../target/debug/mulo}
if [[ ! -x $mulo ]]; then
    echo "there is no program at $mulo: run \"cargo build\" first" >&2
    exit 1
fi
if [[ ${1:-} != "inside" ]]; then
    exec unshare --user --map-root-user --net --pid --fork --kill-child --mount-proc "$0" inside
fi

folder=$(mktemp --directory)

finish() {
    kill $(jobs -p) 2>/dev/null || true
    wait
    umount "$folder"/*.network "$folder"/*.name || true
    rm -r "$folder"
}
trap finish EXIT

# A machine is a network and a name, kept in two files.
make_machine() { # make_machine NAME
    touch "$folder/$1.network" "$folder/$1.name"
    unshare --net="$folder/$1.network" --uts="$folder/$1.name" hostname "$1"
}

on() { # on MACHINE COMMAND...
    nsenter --net="$folder/$1.network" --uts="$folder/$1.name" "${@:2}"
}

node() { # node MACHINE COMMAND...
    on "$1" "$mulo" --home "$folder/$1" "${@:2}"
}

wait_until() { # wait_until MACHINE TEXT: until "mulo peers" shows this text
    local peers
    for _ in {1..120}; do
        peers=$(node "$1" peers 2>/dev/null || true)
        if grep --quiet "$2" <<< "$peers"; then return; fi
        sleep 0.25
    done
    echo "FAILED: on the $1, \"mulo peers\" never showed \"$2\"" >&2
    tail "$folder"/*.log >&2
    exit 1
}

fingerprint() { # fingerprint MACHINE
    node "$1" peers | awk '/this node$/ {print $(NF - 2)}'
}

# Linux describes a battery with some files. Both machines see these instead.
make_battery() {
    mkdir --parents "$folder/power/battery"
    echo Battery > "$folder/power/battery/type"
    echo Charging > "$folder/power/battery/status"
    mount --bind "$folder/power" /sys/class/power_supply
}

make_battery
make_machine laptop
make_machine pc
ip link add eth0 netns "$folder/laptop.network" type veth \
    peer name eth0 netns "$folder/pc.network"

echo "Two nodes start without a network."
for machine in laptop pc; do
    node "$machine" start 2> "$folder/$machine.log" &
done
wait_until laptop "this node"
wait_until pc "this node"

echo "The network arrives, and they find each other. It has no router."
on laptop ip address add 192.168.50.1/24 dev eth0
on pc ip address add 192.168.50.2/24 dev eth0
on laptop ip link set eth0 up
on pc ip link set eth0 up
wait_until laptop "^pc .*not trusted"
wait_until pc "^laptop .*not trusted"

echo "The pc gets another name. Those who do not trust it hear it too."
node pc rename "office pc" > /dev/null
wait_until laptop "^office pc .*not trusted"

echo "They trust each other, and connect."
node laptop trust "$(fingerprint pc)" > /dev/null
node pc trust "$(fingerprint laptop)" > /dev/null
wait_until laptop "^office pc .*trusted, connected"
wait_until pc "^laptop .*trusted, connected"

echo "The pc gets its old name back, and tells the laptop."
node pc rename pc > /dev/null
wait_until laptop "^pc .*trusted, connected"

echo "They are unplugged, and hear until when they can use each other."
echo Discharging > "$folder/power/battery/status"
wait_until laptop "^pc .*trusted, connected, lent until"
wait_until pc "^laptop .*trusted, connected, lent until"

echo "They are plugged in again, and there is no end in sight."
echo Charging > "$folder/power/battery/status"
wait_until laptop "^pc .*trusted, connected$"
wait_until pc "^laptop .*trusted, connected$"

echo "The cable is pulled out. After a while they give up."
on pc ip link set eth0 down
wait_until laptop "^pc .*trusted, but"
wait_until pc "^laptop .*trusted, but"

echo "The cable is back, and so is the connection."
on pc ip link set eth0 up
wait_until laptop "^pc .*trusted, connected"
wait_until pc "^laptop .*trusted, connected"

echo "All is well."
