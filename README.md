# Mulo

Mulo lets machines on a local network share computing power for neural
networks. There is no central server. You decide how much of your machine to
lend, and the more you lend the more you get.

![Two machines training a network together](docs/page-jobs.png)

**State of the project:** a first version that works between machines on the
same network that trust each other. It has been tried on Linux, on processors and on
one NVIDIA GPU, but nobody has run it on Windows yet.

## What you can do with it

| You would like to | With Mulo |
|---|---|
| Train on the computer with the GPU while you work on your laptop | You send the training from the laptop, watch it there, and find the results in a folder of yours |
| Switch the laptop off in the evening | [The other machine goes on alone](docs/share.md#switch-your-machine-off), also with the jobs that wait, or that need what the first one makes. When you are back, you get all that it has done |
| Run many trainings on a few machines | Each goes to the machine where it ends first, or [to the one that you choose](docs/share.md#choose-where-a-job-goes). The others wait for their turn, and a short one can come first |
| Find the best settings | [One command](docs/manifest.md#its-settings) sends a training for each value, and another one shows them from the best to the worst |
| Know in a month what you have tried | Every job keeps its scripts, settings and numbers. You can [write notes and search](docs/manifest.md#how-to-find-it-again), and [free the space](docs/manifest.md#how-to-free-space) of old networks |
| Use a network on a lot of data | The data are divided among the machines, which work on them at the same time |
| Share machines with friends or colleagues | Everyone decides how much to lend and when. Whoever lends more [gets more](docs/merit.md) |

Any neural network works, not only language models, if its scripts are in Python
and use PyTorch or [libraries that can be added](docs/manifest.md#its-libraries), such as
`transformers`. A job is a folder with these scripts and a short file that says how to run
them. They run in a closed container, without network.

**Something else suits you better if you want to:**

- **make a single training faster with several machines.** They can share one, but then
  they average what each has learned, and [this rarely pays](docs/units.md);
- **train a network that is too large for one machine.** Each machine needs room for all
  of it;
- **use machines over the Internet, or those of strangers.** Mulo only works on a local
  network, between people who [trust each other](docs/safety.md);
- **use a GPU that is not made by NVIDIA, or a Mac.** On other GPUs a job runs on the
  processor, and there is no version for macOS;
- **work in a notebook on another machine.** You can watch a script there, but not type
  anything.

A long training should also be able to save its state and go on from it, which takes [a
few lines](docs/manifest.md#how-to-split-it) in most scripts. Without them, it starts from
the beginning whenever it is interrupted. And others usually lend their machine for
an hour at a time, so it could not last longer there.

## Install it

You need:

- a computer with an Intel or AMD processor and a Linux from 2022 or later. On
  Windows, [prepare a Linux](docs/windows.md) first;
- [Docker](https://docs.docker.com/engine/install/) 29 or newer, which [your
  user must be able to
  use](https://docs.docker.com/engine/install/linux-postinstall/);
- the file `mulo-linux-x86_64.tar.gz`, from the releases of this repository or
  from a friend who has it.

Open a terminal in the folder where you saved the file, and run:

    tar --extract --file mulo-linux-x86_64.tar.gz
    cd mulo
    ./mulo install

The first time this takes some minutes, because it builds the image that jobs
run in. It downloads about 300 MB and fills 2 GB of disk, or much more [if there
is a GPU to lend](docs/install.md#lend-an-nvidia-gpu).

From then on Mulo is in the menu of programs, and its node runs whenever you are
logged in. [More about installing](docs/install.md) says how to update it, how to
remove it, and how to use it without installing it.

## Try it

In the same folder, train a small U-Net to find ellipses in noisy pictures, and
then use it on pictures it has never seen. If your terminal does not find `mulo`
yet, log in again, or write `./mulo` instead:

    mulo submit examples/unet/draw.toml
    mulo submit examples/unet/train.toml
    mulo submit examples/unet/infer.toml

The results are in `examples/unet/results/`. Look at
`unet-infer/unit-0/preview.png` there: each row shows a picture, the right answer
and the network's answer.

You do not have to wait for each of them. A job that needs what another one is
making [waits for it](docs/manifest.md#what-other-jobs-have-made) by itself, so
`mulo submit` can also send all three at once.

`mulo submit examples/unet/sweep.toml` trains with four learning rates. To see
which works best, ask for its [metrics](docs/manifest.md#its-metrics) with its
number, which `mulo jobs` shows:

    $ mulo metrics 4
    unit  learning_rate     loss  overlap
       0          0.001   0.1809        0
       1          0.003   0.1209   0.8788
       2           0.01  0.07595   0.8862
       3           0.03  0.07143   0.8513

If each attempt is a long training, [name the settings in its
manifest](docs/manifest.md#its-settings). Then `--try learning_rate=0.001,0.003,0.01`
sends one training for each value.

With the numbers of several jobs, it compares them, for example before and after
a change, and says what you have changed.

A training that works in rounds, such as `train.toml`, also keeps the network of
[its best round](docs/manifest.md#its-best-round), which is not always the last.

A job goes on even if you close the terminal that sent it. If the node stops,
even because the power is cut, its jobs go on when it starts again: a training
from its last round. `mulo jobs` shows how they are going, and how long they
still take as soon as this can be told. `mulo watch 2` shows [what the scripts
of job 2 print](docs/share.md#watch-what-your-scripts-print), on whichever
machine they run. `mulo cancel` stops one. All that a job says stays in a file
next to its results, such as `unet-train.log`. The scripts that it has used stay
there too, in `unet-train.recipe`. With them you can [do the same
again](docs/manifest.md#its-recipe), whatever you have changed since.

You do not have to stay and watch. You can even close the lid of a laptop: while
it is plugged in, it [stays awake](docs/share.md#keep-the-computer-awake) until
your jobs are done, or until [other machines can do
them](docs/share.md#switch-your-machine-off) without it. If a job takes more than
ten seconds, a notification on your desktop says when it is done, or that it has
failed. This needs the program `notify-send`, which most desktops already have. A
[command of yours](docs/notify.md) can also send a message to your phone.

If a job has to wait for its turn, your own machine [tries it for a
minute](docs/manifest.md#how-to-find-its-mistakes-early), so you hear of most mistakes
at once.

A job that failed or was cancelled keeps what was ready. Once you have corrected
what was wrong, `mulo resume` goes on from there. It can also make a training
longer: write a larger number of `rounds` in its manifest first.

## Train your own network

This makes a folder with a small training that works as it is, and says which
files to change:

    mulo new my-training

The first part of `code/train.py` is yours: the network, the data and how to
train. The second part is what Mulo needs, and suits most networks as it is.
[How to write a job](docs/manifest.md) explains the rest, such as how to try
several settings at once and how to divide the data among machines.

## Use it from a page

All of this can also be done without a terminal. Choose Mulo in the menu of
programs, or run:

    mulo open

The node opens a page in your browser. There you choose how much to lend, make
jobs, send them, watch what their scripts print, and answer the machines that
would like to share with yours. While a network trains, the page draws how its
metrics change from round to round, next to those of other trainings if you
like. It only works on this computer, and only for you.

![Choosing how much of the laptop to lend](docs/page-lend.png)

## Use more machines

Install Mulo on each machine. The nodes find each other by themselves:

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
one of them is switched off. A training that runs on the pc even [goes on without
your laptop](docs/share.md#switch-your-machine-off).

Each training goes to the machine where it ends first, and several of them wait for
each other there. To see where one would go, or to decide by yourself, before you
send it or while it runs:

    mulo where train.toml
    mulo submit train.toml --on pc
    mulo move 12 --on laptop

One that takes five minutes does not have to wait for one that takes all night:

    mulo submit short.toml --first

[Share with other machines](docs/share.md) says more about this, about how much
each machine lends and what its owner gets back, and how a job can wake one that is
asleep.

## Where to go from here

To use it:

- [Share with other machines](docs/share.md): which machine does what, who can
  see what, how much you lend, and what you get back.
- [How to write a job](docs/manifest.md): with your own scripts and your own
  data.
- [Get a message when a job ends](docs/notify.md), for example on your phone.
- [Train YOLO](examples/yolo/README.md): an example that finds things in
  pictures, also in yours.
- [More about installing](docs/install.md): graphics cards, updates and removal.
- [Mulo on Windows](docs/windows.md).

To understand it:

- [The idea](docs/ideas.md): why lending computing power is harder than sharing
  files, and what Mulo does about it.
- [Work units and rounds](docs/units.md), [Checking results](docs/checking.md),
  [Merit](docs/merit.md) and [Safety](docs/safety.md): the answers, one by one.

To work on it:

- [How the code works](docs/architecture.md): start here to read it.
- [What nodes say to each other](docs/protocol.md).
- [Decisions](docs/decisions.md) and [Measurements](docs/measurements.md).

## License

Mulo is free software: you can use, study, change and share it under the
[GNU General Public License](LICENSE), version 3 or any later one. Whoever gets
it from you, changed or not, must be able to get its source code too, under the
same license. Mulo comes without any warranty.

Your scripts, your data and the networks that you train stay yours. The
[examples](examples), and what `mulo new` makes, are there to be changed, so
they come [without conditions](examples/LICENSE). The one for YOLO uses a
library with a [license of its own](examples/yolo/README.md#go-on-with-it).

Copyright 2026 Antonio Capone. The source code is at
<https://github.com/antoniocapone/Mulo>.
