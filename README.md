# Mulo

Mulo lets machines on a local network share computing power for neural
networks. It works like eMule did for files: there is no central server, you
decide how much of your machine to lend, and the more you lend the more you
get.

A job is a folder of scripts, run in a container without network. Any network
works, for training as well as for inference.

- [docs/plan.md](docs/plan.md): the goal, the decisions and the measurements
  behind them.

**State of the project:** a node runs jobs on its own machine. Working together
over the network comes next.

## Try it

You need Linux, [Rust](https://rustup.rs) and [Docker](https://docs.docker.com/engine/install/) 29 or newer.

Build the image that jobs run in, and the `mulo` command:

    docker build --tag mulo/torch:cpu --file images/torch/Dockerfile.cpu images/torch
    cargo install --path .

Start the node, and leave it running:

    mulo start

In another terminal, train a small U-Net to find ellipses in noisy pictures,
and then use it on pictures it has never seen:

    mulo submit examples/unet/draw.toml --results examples/unet/data
    mulo submit examples/unet/train.toml
    mulo submit examples/unet/infer.toml

The results are in `results/`. Look at `results/unet-infer/unit-0/preview.png`:
each row shows a picture, the right answer and the network's answer.

`mulo submit examples/unet/sweep.toml` trains with four learning rates to see
which works best.

## Write your own job

Copy one of the manifests in [examples/unet](examples/unet) and change it. Your
script finds its files in `/job` and `/in`, and must write its results to
`/out` as `safetensors`, `json`, `csv`, `npy` or `png` files.
[work_unit.py](examples/unet/code/work_unit.py) shows everything else that a
script needs to know.
