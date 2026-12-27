# Mulo on Windows

On Windows, Mulo runs in WSL2, the Linux that Windows can have inside. It is the
same program as anywhere else, so a computer with Windows and one with Linux can
work for each other.

**Nobody has tried this on a real Windows yet.** The guide follows what
Microsoft writes about WSL2 and what its source code does. On a Linux that we
made look like it, the page opened, and two machines found each other and ran
each other's jobs. If you are the first to try, see [what to look at
first](#what-to-look-at-first).

## Set it up

You need Windows 11, version 22H2 or newer. With an older one, you can only
[connect the machines by hand](#if-the-machines-do-not-find-each-other).

**1. Install Linux.** Open PowerShell as administrator, run this command, and
restart the computer:

    wsl --install

Linux is now among your programs, and is called Ubuntu. When you open it for the
first time, it asks for a name and a password of your choice.

**2. Let Linux use the network of Windows**, or the other machines cannot find
it. This command opens the settings of WSL2 from PowerShell:

    notepad "$env:USERPROFILE\.wslconfig"

Write these lines there and save them. Then run `wsl --shutdown`.

    [wsl2]
    networkingMode=mirrored

**3. Go on as on Linux.** Open Ubuntu, and follow [the first
page](../README.md#install-it) in its window. Only three things are different:

- You need the [Docker for
  Ubuntu](https://docs.docker.com/engine/install/ubuntu/), installed inside
  Linux. You do not need Docker Desktop.
- Unpack Mulo in your home folder of Linux, because the folders of Windows are
  slow to read from there. If the file is among your downloads, these commands
  do it, with your name in the place of `ada`:

      cd
      tar --extract --file /mnt/c/Users/ada/Downloads/mulo-linux-x86_64.tar.gz

- `./mulo install` cannot work there, because Windows stops Linux when no window
  uses it. Build the image with `./mulo prepare` instead. Then `./mulo start`
  runs the node, for as long as its window is open. Give the other commands in a
  second window, always as `./mulo` and in the same folder.

## What is different

- **The page** opens in the browser of Windows, with `mulo open` as always.
- **Linux gets half of the memory of the computer**, and Mulo lends half of
  that. To lend more, use `mulo share --memory 16GB`, and if that is not enough
  give more to Linux, with `memory` in [the settings of
  WSL2](https://learn.microsoft.com/en-us/windows/wsl/wsl-config).
- **Files.** Linux sees those of Windows in `/mnt/c/Users`. Windows shows those
  of Linux in its File Explorer, and "Open results" on the page takes you there.
- **Notifications.** Windows does not show those of Linux. To know when a job
  ends, look at the page or at the terminal.
- **Sleep.** Mulo cannot keep Windows awake, nor let others wake it. In its
  settings, choose that the computer never goes to sleep while it is plugged in,
  and what closing the lid does.
- **Other people who use the computer.** Linux does not know who started a
  program of Windows, so it cannot turn away the browsers of the others. But
  without the key that `mulo open` gives to yours, the page tells them nothing
  and does nothing for them.

## Lend an NVIDIA GPU

Install the [driver](https://www.nvidia.com/drivers/) in Windows, and none in
Linux. The rest is [the same as on any Linux](install.md#lend-an-nvidia-gpu).

[NVIDIA says](https://docs.nvidia.com/cuda/wsl-user-guide/index.html) that there
is little "pinned" memory there, so some trainings may fail. If one does, try it
without `pin_memory=True` in its script.

## If the machines do not find each other

Connect them by hand, from the computer with Windows. Its Linux can call the
others, but they may not be able to call it. On the other machine, `mulo peers`
shows a command. Run it in Linux on Windows, with the address of that other
machine:

    mulo trust 2ed06b60f2343… --address 192.168.1.20:47600

The other machine then shows a request to answer. If both have Windows, step 2
is necessary on both, and so is this command.

## What to look at first

If you try all this on a real Windows, these are the things that could go wrong,
the most important first:

1. `cargo test --test local -- --ignored` tries real containers for a minute or
   two. It needs Rust and a copy of the repository. If it fails, containers may
   be less closed than on Linux: do not lend the machine.
2. `mulo open` shows the page. If no browser opens, copy the address into one.
   If that cannot connect, it may be [a defect of some versions of
   WSL2](https://github.com/microsoft/WSL/issues/41137).
3. `mulo peers` shows the other machine without any help, and the other way
   round.
4. A job goes from each of the two machines to the other.
5. With a GPU, `mulo start` says that the image is ready on `cuda`.
6. When you close the window of the node, the other machine sees it leave at
   once.
