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
- [docs/windows.md](docs/windows.md): how to use it on Windows.

**State of the project:** a first version that works between machines on the
same network that trust each other. It has been tried on Linux and on processors
only: nobody has run it on a GPU yet, nor on Windows.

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
is a GPU to lend](#lend-an-nvidia-gpu).

From then on Mulo is in the menu of programs, and its node runs whenever you are
logged in. To see what the node says, run `journalctl --user --unit mulo`.

If a machine only lends its power, and nobody is usually logged in, run
`loginctl enable-linger` on it too: its node will start with the computer.

If you would rather not install anything, build the image with `./mulo prepare`.
Then `./mulo start` runs the node until you press Ctrl-C.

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

`mulo submit examples/unet/sweep.toml` trains with four learning rates. To see
which works best, compare the `metrics.json` that each of them leaves.

[examples/yolo](examples/yolo) trains YOLO to find things in pictures, also in
your own.

A job goes on even if you close the terminal that sent it. If the node stops,
even because the power is cut, its jobs go on when it starts again: a training
from its last round. `mulo jobs` shows how they are going, and `mulo cancel`
stops one.

You do not have to stay and watch. If a job takes more than ten seconds, a
notification on your desktop says when it is done, or that it has failed. This
needs the program `notify-send`, which most desktops already have.

A job that failed or was cancelled keeps what was ready. Once you have corrected
what was wrong, `mulo resume` goes on from there. It can also make a training
longer: write a larger number of `rounds` in its manifest first.

## Use it from a page

All of this can also be done without a terminal. Choose Mulo in the menu of
programs, or run:

    mulo open

The node opens a page in your browser. There you choose how much to lend, send
jobs and follow them, and answer the machines that would like to share with
yours. It only works on this computer, and only for you.

![Choosing how much of the laptop to lend](docs/page-lend.png)

![Two machines training a network together](docs/page-jobs.png)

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
one of them is switched off.

`mulo peers` also shows until when a machine is lent, and how fast files travel
to it and from it:

    pc                   17f2-81f4-11e8-6651  trusted, connected, lent until 23:30, 11 MB/s to it

A job with large files to send says how it is going:

    unit 0 on pc: sending files, 330 MB left, at 11 MB/s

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

There is no port to open. A firewall only has to let mDNS through, as `ufw`
does by default. Where that is not possible, `mulo peers` explains how to
connect by hand.

## Who can see what

What two machines say to each other is encrypted, and each proves who it is.
Anyone else on the network can see the name, the address and the public key of a
machine, because this is how machines find each other. They cannot see what it
is working on.

**Whoever lends you a machine can read what you send to it**, scripts and data
alike. It stays on their disk after the job too, until other jobs need the room.
So send private data only to machines whose owners may see them: name those
machines with `--on`.

**The machines that you trust see how much each of them did for you**, and on
which day, but not what the work was about. They need this to reward whoever
helps their friends.

**Whoever you lend your machine to runs programs on it.** They run in closed
containers, which cannot reach the network or your files, and cannot take more
than you lend. But a container is not a perfect barrier, above all when it uses
a GPU, so trust only people that you know. If you change your mind, this cuts
the other machine off at once, and so does a button on the page:

    mulo distrust 17f2-81f4-11e8-6651

## Choose how much to lend

A node lends half of the machine, unless its owner decides otherwise:

    mulo share --cpus 4 --memory 8GB --hours 22-8

Changes take effect at once, and `mulo share` alone shows what is lent. Your own
jobs on this machine have the same limits, but they run at any hour. With
`--hours never`, only they do.

When you need the machine for yourself, take it back. Some notice helps the
others:

    mulo share --stop-in 10m

They see at once until when it is lent, and only give it work that should be
done by then. When the time comes, whatever they still run there stops, and
starts again on another machine. Nobody gains or loses credit for it. The
machine is then yours, even after a restart, until you lend it again:

    mulo share --hours always

The page has buttons for both. The work of others stops in the same way when the
hours that you have chosen end, and when you stop the node.

A laptop is lent only while it is plugged in. When you unplug it, the work of
others goes on for two minutes, in case you are only moving to another room, and
then stops too. To lend it even while it runs on its battery:

    mulo share --on-battery

`mulo share --only-plugged-in` takes this back.

A work unit, such as one round of a training, may take an hour at most. If a job
needs more, raise this limit on the machines that should run it, your own
included:

    mulo share --longest 6h

The jobs of others may bring only the libraries that you allow:

    mulo share --allow timm einops

You do not have to guess which ones: `mulo share` and the page show who would
like to bring what. `--forbid` takes back what you have allowed, and
`mulo share --help` lists all that you can choose.

What you lend comes back. When several nodes want the same machine, it is shared
in proportion to the work they did for its owner. What they did for the machines
that the owner trusts counts too, but half as much. `mulo credits` shows the
account with each node:

    $ mulo credits
                           did for us    used here   signed for  friends owe   share
    mac                             0           59           53            0      4%
    pc                           1035            0            0            0     71%
    tablet                          0          406          359         1047     25%

This tablet has never worked for us. But it has worked for the pc, and we owe
the pc something, so the tablet gets much more than the mac, which is new.

## Keep what your machine has earned

The others recognise your machine by a secret key, and remember what it did for
them. If its disk breaks, the key is gone, and the machine starts again as a
stranger. So save it now and then, for example on a USB stick:

    mulo backup /media/stick/laptop.tar

This file holds the key, your choices, the machines that you trust, and the
credits, but no jobs. Keep it where only you can read it, because whoever has it
can pass for your machine. You can use the same name every time.

On a new disk, or on a new computer, unpack Mulo again and then:

    ./mulo restore /media/stick/laptop.tar
    ./mulo install

Your friends have nothing to do: for them, your machine is back. But it has
forgotten what theirs did for it after the backup, so a recent one is fairer. If
you have stopped trusting a machine in the meantime, do it again.

Do not go on with the old computer as well. To the others, two machines with the
same key would be one.

## Lend an NVIDIA GPU

You also need the driver of the GPU, and
[nvidia-container-toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)
1.17.8 or newer. If you install them after Mulo, build the image again, because
there is another one for GPUs. This downloads about 3 GB:

    mulo prepare

The command says which GPU it has found, or why it cannot be lent. Then start
the node again, which `mulo install` does too, and lend the GPU:

    mulo share --gpu

`mulo share --no-gpu` takes it back.

## Write your own job

Copy one of the manifests in [examples](examples) and change it. Your script
finds its files in `/job` and `/in`, and must write its results to `/out` as
`safetensors`, `json`, `csv`, `npy` or `png` files. If it imports something that
is not in the image, name it in the manifest:

    libraries = ["timm", "einops"]

[docs/manifest.md](docs/manifest.md) explains the rest, including how your data
reach the other machines, and how Mulo makes sure that they give the right
results.

## Update it

Update Mulo on all your machines together. Two versions that do not understand
each other do not connect, and `mulo peers` says so. On each machine, unpack the
new file as you did the first time, and run in its folder:

    ./mulo prepare
    ./mulo install

The first command takes a second, unless the image has changed. The second one
puts the new program in the place of the old one, and starts the node again. Its
jobs go on from where they were.

## Remove it

    mulo uninstall

This stops the node, and takes Mulo out of the menu of programs. The program
stays, and so does what the node remembers, in case you come back: the command
says where they are. To free the disk, delete the image too:

    docker image rm mulo/torch:cpu

The one made for GPUs is called `mulo/torch:cuda`.

## Build it yourself

You need [Rust](https://rustup.rs) and a C compiler such as `gcc`. In your copy
of this repository, run:

    cargo install --path .
    mulo prepare
    mulo install

If your terminal does not find `mulo`, add `~/.cargo/bin` to your `PATH`. To
update it, run `git pull` and then the same three commands.

`scripts/package.sh` makes the file that you can give to others. But a program
only runs well on a Linux that is not older than the one where it was built, so
the file for everybody [is made by GitHub](.github/workflows/package.yml).

## License

Mulo is free software: you can use, study, change and share it under the
[GNU General Public License](LICENSE), version 3 or any later one. Whoever gets
it from you, changed or not, must be able to get its source code too, under the
same license. Mulo comes without any warranty.

Your scripts, your data and the networks that you train stay yours. The
[examples](examples) are there to be copied, so they come
[without conditions](examples/LICENSE). The one for YOLO uses a library with a
[license of its own](examples/yolo/README.md#go-on-with-it).

Copyright 2026 Antonio Capone. The source code is at
<https://github.com/antoniocapone/Mulo>.
