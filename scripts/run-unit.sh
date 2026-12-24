#!/usr/bin/env bash
# Runs one work unit by hand, locked down exactly as a node would.
#
#   scripts/run-unit.sh RESULTS_FOLDER [DOCKER_OPTIONS...] -- COMMAND...
#
# For example, to train for 100 steps:
#
#   scripts/run-unit.sh /tmp/trained \
#       --volume "$PWD/examples/unet/code:/job:ro" \
#       --volume "$PWD/examples/unet/results/unet-draw/unit-0:/in/data:ro" \
#       -- python /job/train.py --steps 100
#
# Settings: IMAGE, CPUS, MEMORY, TIMEOUT. On a machine with an NVIDIA GPU, set
# IMAGE=mulo/torch:cuda and add "--gpus all --env MULO_DEVICE=cuda".
set -euo pipefail

image=${IMAGE:-mulo/torch:cpu}
cpus=${CPUS:-4}
memory=${MEMORY:-4g}
timeout=${TIMEOUT:-15m}

results_folder=$1
shift
docker_options=()
while [[ $1 != "--" ]]; do
    docker_options+=("$1")
    shift
done
shift

# The unit gets no network, no privileges and no way to write outside /out and
# /tmp. /out is a volume that Docker deletes together with the container.
container=$(docker create \
    --network none \
    --read-only \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=1g \
    --volume /out \
    --user 65534:65534 \
    --cap-drop ALL \
    --security-opt no-new-privileges \
    --pids-limit 512 \
    --shm-size 1g \
    --cpus "$cpus" --env OMP_NUM_THREADS="$cpus" \
    --memory "$memory" --memory-swap "$memory" \
    --env MULO_UNIT=0 --env MULO_UNITS=1 --env MULO_ROUND=0 \
    --env MULO_SEED=1 --env MULO_DEVICE=cpu \
    "${docker_options[@]}" \
    "$image" "$@")
trap 'docker rm --force --volumes "$container" >/dev/null' EXIT

timeout "$timeout" docker start --attach "$container"

mkdir -p "$results_folder"
docker cp --quiet "$container:/out/." "$results_folder"
