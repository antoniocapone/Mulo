# More about installing

[The first page](../README.md#install-it) shows the usual way. This one is about
graphics cards, updates, and everything else that is only needed now and then.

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

## Update it

Update Mulo on all your machines together. Two versions that do not understand
each other do not connect, and `mulo peers` says so. On each machine, unpack the
new file as you did the first time, and run in its folder:

    ./mulo prepare
    ./mulo install

The first command takes a second, unless the image has changed. The second one
puts the new program in the place of the old one, and starts the node again. Its
jobs go on from where they were.

## Lend a machine that nobody uses

The node runs while you are logged in. If a machine only lends its power, and
nobody is usually logged in, run `loginctl enable-linger` on it too: its node will
start with the computer.

## Use it without installing it

In the folder that you have unpacked, build the image with `./mulo prepare`. Then
`./mulo start` runs the node until you press Ctrl-C.

A node that was installed runs by itself. To see what it says, run
`journalctl --user --unit mulo`.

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
the file for everybody [is made by GitHub](../.github/workflows/package.yml).
