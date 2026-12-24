#!/usr/bin/env bash
# Shows how far apart two kinds of machine drift when they train the same U-Net.
#
#   scripts/compare-machines.sh "DOCKER_OPTIONS_A" "DOCKER_OPTIONS_B"
#
# Processors round numbers differently, and training amplifies the difference.
# This tells how strictly two nodes' results can be compared.
#
# Draw the pictures first, as explained in the README. On a machine with an
# NVIDIA GPU, compare its processor with its GPU:
#
#   IMAGE=mulo/torch:cuda scripts/compare-machines.sh "" "--gpus all --env MULO_DEVICE=cuda"
set -euo pipefail
cd "$(dirname "$0")/.."

work_folder=$(mktemp --directory)
trap 'rm -r "$work_folder"' EXIT

train() { # train STEPS NAME DOCKER_OPTIONS...
    scripts/run-unit.sh "$work_folder/$1/$2" \
        --volume "$PWD/examples/unet/code:/job:ro" \
        --volume "$PWD/examples/unet/results/unet-draw/unit-0:/in/data:ro" \
        "${@:3}" -- python /job/train.py --steps "$1" >/dev/null
}

train 0 start
for steps in 1 10 100; do
    # Word splitting is wanted here: each argument holds several options.
    # shellcheck disable=SC2086
    train "$steps" a $1 &
    # shellcheck disable=SC2086
    train "$steps" b $2 &
    wait
done

chmod --recursive a+rX "$work_folder"
scripts/run-unit.sh "$work_folder/table" \
    --volume "$PWD/scripts:/job:ro" --volume "$work_folder:/in:ro" \
    -- python /job/compare_checkpoints.py
