# Mulo

Mulo lets machines on a local network share computing power for neural
networks. It works like eMule did for files: there is no central server, you
decide how much of your machine to lend, and the more you lend the more you
get.

A job is a folder of scripts, run in a container without network. Any neural
network works, for training as well as for inference, and a job can bring the
libraries that it needs, such as `transformers`.

- [docs/architecture.md](docs/architecture.md): how the code works. Start here
  to read it.
- [docs/manifest.md](docs/manifest.md): how to write your own job.
- [docs/plan.md](docs/plan.md): the goal, the decisions and the measurements
  behind them.
- [docs/protocol.md](docs/protocol.md): what nodes say to each other.

**State of the project:** a first version that works between machines on the
same network that trust each other. It has been tried on processors only: nobody
has run it on a GPU yet.

## Try it

You need Linux, [Rust](https://rustup.rs) and
[Docker](https://docs.docker.com/engine/install/) 29 or newer.

Build the image that jobs run in, and the `mulo` command:

    docker build --tag mulo/torch:cpu images/torch
    cargo install --path .

If your terminal cannot find `mulo` afterwards, add `~/.cargo/bin` to your
`PATH`. Start the node, and leave it running:

    mulo start

In another terminal, train a small U-Net to find ellipses in noisy pictures,
and then use it on pictures it has never seen:

    mulo submit examples/unet/draw.toml
    mulo submit examples/unet/train.toml
    mulo submit examples/unet/infer.toml

The results are in `examples/unet/results/`. Look at
`unet-infer/unit-0/preview.png` there: each row shows a picture, the right answer
and the network's answer.

`mulo submit examples/unet/sweep.toml` trains with four learning rates to see
which works best.

A job goes on even if you close the terminal that sent it. If the node stops,
even because the power is cut, its jobs go on when it starts again: a training
from its last round. `mulo jobs` shows how they are going, and `mulo cancel`
stops one.

A job that failed or was cancelled keeps what was ready. Once you have corrected
what was wrong, `mulo resume` goes on from there. It can also make a training
longer: write a larger number of `rounds` in its manifest first.

## Use it from a page

All of this can also be done without a terminal:

    mulo open

The node opens a page in your browser. There you choose how much to lend, send
jobs and follow them, and answer the machines that would like to share with
yours. It only works on this computer, and only for you.

![Choosing how much of the laptop to lend](docs/page-lend.png)

![Two machines training a network together](docs/page-jobs.png)

To have Mulo in the menu of programs, and its node running whenever you are
logged in, stop the node in the terminal and run:

    mulo install

Run it again after an update of Mulo: the node starts anew, and its jobs go on.
`mulo uninstall` undoes it.

If a machine only lends its power, and nobody is usually logged in, run
`loginctl enable-linger` on it too: its node will start with the computer.

## Use more machines

Start a node on each machine. They find each other by themselves:

    $ mulo peers
    laptop               4d3a-a6e1-7381-4d91  this node
    pc                   17f2-81f4-11e8-6651  not trusted

A node refuses everyone until its owner says otherwise, because whoever it
trusts can run programs on it. Check that the other machine shows the same
fingerprint, and trust it. Do this on both machines:

    mulo trust 17f2-81f4-11e8-6651

From the page it is easier: as soon as one machine trusts the other, the other
shows a request to answer, with the fingerprint to compare.

That is all. From now on `mulo submit` uses both machines, and a job survives if
one of them is switched off.

A machine is called like the computer, unless you choose another name. Click on
the one that its page shows, or run this on it:

    mulo rename "office pc"

The others see the new name at once, or when they are back.

If you would rather choose, name the machine that a job goes to. The page has a
button for each of them:

    mulo submit examples/unet/train.toml --on pc

The job waits for that machine if it is not around. If you change your mind,
cancel the job and resume it elsewhere:

    mulo cancel 3
    mulo resume 3 --on laptop

Update Mulo on all your machines together. Two versions that do not understand
each other do not connect, and `mulo peers` says so.

There is no port to open. A firewall only has to let mDNS through, as `ufw`
does by default. Where that is not possible, `mulo peers` explains how to
connect by hand.

## Choose how much to lend

A node lends half of the machine, unless its owner decides otherwise:

    mulo share --cpus 4 --memory 8GB --hours 22-8

Changes take effect at once, and `mulo share` alone shows what is lent. With
`--hours never` only your own jobs run on your machine.

The jobs of others may bring only the libraries that you allow:

    mulo share --allow timm einops

You do not have to guess which ones: `mulo share` and the page show who would
like to bring what.

What you lend comes back. When several nodes want the same machine, it is shared
in proportion to the work they did for its owner. `mulo credits` shows the
account with each node:

    $ mulo credits
                           did for us    used here   signed for   share
    pc                          12300            0            0     88%
    old-laptop                    900          410          405      8%
    tablet                          0            0            0      4%

## Lend an NVIDIA GPU

You also need `nvidia-container-toolkit` 1.17.8 or newer, and the image made for
GPUs:

    docker build --tag mulo/torch:cuda --build-arg DEVICE=cu132 images/torch

For the GTX 10 series and older cards, see the note at the top of that file.
Then start the node again, and lend the GPU:

    mulo share --gpu

## Write your own job

Copy one of the manifests in [examples/unet](examples/unet) and change it. Your
script finds its files in `/job` and `/in`, and must write its results to
`/out` as `safetensors`, `json`, `csv`, `npy` or `png` files. If it imports
something that is not in the image, name it in the manifest:

    libraries = ["timm", "einops"]

[docs/manifest.md](docs/manifest.md) explains the rest, including how your data
reach the other machines, and how Mulo makes sure that they give the right
results.
