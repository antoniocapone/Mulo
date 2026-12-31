# Safety

Whoever lends a machine runs programs that others wrote, on the computer where
their own files are. This page is about what stands between the two.

## Only people that you know

A node refuses everyone until its owner decides to trust them. A node is known by
its public key, and its *fingerprint* is a short form of it that two people can
compare. The connection proves that whoever answers has the secret key that goes
with it, and all that travels is encrypted.

What a machine hears on the network, such as the name of another one, proves
nothing. It is only used to know where to call.

## A closed container

A unit runs in a container that has

- no network;
- nothing that it can write to, except the folder for its results and a small one
  for temporary files;
- no administrator, and none of the special rights that Linux gives to some
  programs;
- limits on processors, memory, processes, time and disk.

If the disk of the machine is almost full, everything stops. When a program
crashes, the system does not keep a copy of its memory, which would be outside of
these limits.

## Nothing that the owner has not allowed

- **Images.** A job cannot bring its own. A node never builds or downloads one by
  itself: only a command of its owner does.
- **Libraries.** A job can bring those that the owner of the machine has allowed
  by name. The node that sends the job gets them for everyone, in the only
  container that has a network, and nothing runs there except the program that
  installs them. This is an agreement and not a barrier: a job could copy a
  library among its scripts. Either way its code runs in the closed container.

## Whoever is away

A machine can [go on with a training](share.md#switch-your-machine-off) whose
requester is switched off. It gets nothing more by this than before: every round runs
in the same closed container, waits for its turn, and stops when the owner takes the
machine back. Only the one that has sent a training can ask for it or stop it. If the
owner no longer trusts that machine, its trainings stop at once. The owner also decides
for how long to work for someone who is away, and [can refuse
it](share.md#choose-how-much-to-lend).

## Results are data, never programs

A worker could send back a file that attacks whoever opens it. So only
`safetensors`, `json`, `csv`, `npy` and `png` files are accepted. The usual
format of PyTorch is not among them, because it can carry programs.

Whatever is written by others, such as the name of a machine or a line that a
program prints, is shown as plain text and loses the characters that could take
control of a terminal. A program may only choose its colours. You can [watch
it](share.md#watch-what-your-scripts-print), but nobody can type anything into
it.

## The page is for the owner alone

The page in the browser can do almost all that the owner can. So it only answers on the
same computer, to programs of the same person, and with a key that `mulo open`
gives to the browser. Inside Windows, Linux cannot tell people apart, and there
only the key counts.

One thing can only be done in the terminal: to choose the [command that runs when a
job ends](notify.md). It runs outside the containers, with all that the owner may
do.

## What this does not solve

- **A container is not a perfect barrier**, above all with a graphics card. With
  an old version of NVIDIA's tools a container could take over the machine
  ([CVE-2025-23266](https://nvd.nist.gov/vuln/detail/CVE-2025-23266)), so Mulo
  does not lend a graphics card with them.
- **Whoever lends a machine can read what it receives**, scripts and data alike.
  [Who can see what](share.md#who-can-see-what) says what to do about it.

This is why Mulo only works between people who trust each other. To work with
strangers it would need stronger walls, as [Decisions](decisions.md#not-in-this-version)
says.
