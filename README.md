# Mulo

Mulo lets machines on a local network share computing power for neural
networks. It works like eMule did for files: there is no central server, you
decide how much of your machine to lend, and the more you lend the more you
get.

[docs/plan.md](docs/plan.md) explains the goal and the decisions behind it.

## State of the project

The container that runs a job is ready and measured. The node that shares it
with other machines is being written.

## Try the example by hand

The example trains a small U-Net to find ellipses in noisy pictures. You need
Docker.

Build the image that jobs run in:

    docker build --tag mulo/torch:cpu --file images/torch/Dockerfile.cpu images/torch

Draw the pictures, then train for 300 steps:

    scripts/run-unit.sh examples/unet/data \
        --volume "$PWD/examples/unet/code:/job:ro" \
        -- python /job/make_data.py

    scripts/run-unit.sh results/trained \
        --volume "$PWD/examples/unet/code:/job:ro" \
        --volume "$PWD/examples/unet/data:/in/data:ro" \
        -- python /job/train.py --steps 300
