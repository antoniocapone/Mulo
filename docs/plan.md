# The plan

What we are building, why it is built this way, and what we measured on the
way. [architecture.md](architecture.md) describes the code itself.

## The goal

eMule let people share files, and gave more to those who shared more. Mulo does
the same with computing power for neural networks:

- there is no central server;
- each owner decides how much of their machine to lend;
- jobs get computing power in proportion to the work their owner has done for
  others;
- lending a machine is safe, even though it runs other people's code.

The first version works on a local network only. Nodes find each other without
any configuration, as LocalSend does.

**What not to expect.** Splitting *one* training between a fast GPU and a slow
laptop does not make it faster. The gain is using the GPU from any machine, and
spreading work that is independent.

## Decisions

| Decision | Reason |
|---|---|
| The node is written in Rust | One fast program with no runtime to install |
| A job is a set of scripts run in a container | Any network and any library works, not only language models |
| Training and inference from the start | Both are the same thing: work units that read files and write files |
| The requester coordinates its own job | No central server, and nobody else has to be trusted with it |
| `iroh` for connections | Every node is a cryptographic key, and all traffic is encrypted |
| mDNS to find nodes | Firewalls usually let it through. We tested a multicast group of our own and LocalSend's: `ufw` drops both |
| Every machine says its own name to those that it connects with | What is heard on the network proves nothing, so there a stranger could rename a machine that we trust |
| Credit is kept between pairs of nodes, as in eMule | There is no global score to forge, and inventing identities earns nothing |
| A job can bring libraries, and its own node gets them | Otherwise every library would need a new image on every machine. This way units still have no network, and all machines use the same files |
| Each owner allows libraries by name | Jobs change more often than images, and owners should know what their machine is used for |
| The machines for a job are chosen when it is sent, not in its manifest | Names of machines only mean something on one network, while a manifest can be given to anyone |
| After a stop, a training goes on from its last whole round | What a round leaves is all that the next one needs, so scripts do not have to know how to save themselves |
| The graphical interface is a page in the browser, served by the node | Every computer has a browser already, and the page is a few plain files that anyone can read |
| The page and the terminal give the same commands | Whatever one can do, so can the other |

## One building block: the work unit

A work unit is a container that reads files and writes files.

| Inside the container | Content |
|---|---|
| `/job` (read only) | The job's scripts |
| `/in` (read only) | Its inputs, and the state left by the previous round |
| `/libraries` (read only) | The libraries that the job brings |
| `/out` | Where results go |
| `MULO_UNIT`, `MULO_UNITS`, `MULO_ROUND`, `MULO_SEED`, `MULO_DEVICE` | Which piece to do, and whether on `cpu` or `cuda` |

Two kinds of job cover everything we need:

- **`map`**: independent units. Inference on many pictures, or trying several
  settings.
- **`rounds`**: every unit of a round starts from the same state, trains for a
  while, and the results are averaged into the state of the next round. With
  one unit per round this is ordinary training with checkpoints.

## Safety

Nodes run other people's code, so:

- **Only trusted nodes.** Everyone is refused until the owner decides to trust
  them, after comparing fingerprints.
- **A closed container.** No network, read-only files, no root, no
  capabilities, and limits on processors, memory, processes, time and disk.
- **Only images the owner has approved.** A job cannot bring its own.
- **Only libraries the owner has allowed.** The container that gets them is the
  only one with a network, and it runs nothing but pip. Allowing is an
  agreement and not a barrier: a job could copy a library among its scripts.
  Either way its code runs in the closed container.
- **Results are data, never code.** Only `safetensors`, `json`, `csv`, `npy`
  and `png` files are accepted, and never pickle.
- **No GPU with an old NVIDIA toolkit.** Before 1.17.8 a container could take
  over the machine (CVE-2025-23266).
- **The page is for the owner alone.** It answers only on the same computer, to
  programs of the same user, and with a key that `mulo open` gives to the
  browser. Names chosen by others are shown as text, never as HTML.

What this does not solve: a container with a GPU is not an absolute barrier,
and whoever lends a machine can read the scripts and data they receive. That is
why this version works only between nodes that trust each other.

## Merit

- **Credit for verified work only.** The requester records what it received and
  gives the worker a signed receipt.
- **Work is paid, not time.** All units of a job are worth the same: the median
  of their duration multiplied by the speed of the machine. Being slow does not
  pay more. Workers say by themselves how fast they are, so once the requester
  has run a unit of the job on its own machine, only its own measures count.
- **A proportional queue.** A busy machine is shared in proportion to what its
  owner still owes each requester, with a small share for newcomers.
- **A lie costs credit.** A node that gives a wrong result loses all the credit
  it has not spent yet, and `mulo peers` shows how many times it happened.

eMule's own formula stops growing at ten times the normal priority, so it is
not proportional. We simulated a machine wanted by three requesters who had
given it 300, 100 and 0 units of work, over the first 40 turns:

| Rule | 300 | 100 | 0 |
|---|---|---|---|
| eMule's formula | 48% | 48% | 5% |
| **Proportional queue** | **72%** | **25%** | **2%** |

## What we measured

All on the same laptop (Intel i5-13420H), with the U-Net in `examples/unet` if
we do not say otherwise.

**Starting a container costs 0.2 seconds, or 1.3 with PyTorch.** A work unit
should last at least half a minute, so that this stays below 5%.

**Training on two different machines gives different weights.** The table shows
how far apart two results are, compared to how much the training changed the
weights:

| Steps | Same machine | 3 or 2 threads | AVX2 or generic instructions |
|---|---|---|---|
| 1 | 0 | 0.000002 | 0.00002 |
| 10 | 0 | 0.0003 | 0.0004 |
| 100 | 0 | 0.50 | 0.67 |

Processors round numbers slightly differently and training amplifies the
difference. The trained networks are equally good (0.842 against 0.849
overlap), but their weights cannot be compared. The same machine, instead,
repeats its result bit by bit.

**Inference on different machines gives the same result**: not one pixel in a
million changed.

So results are verified in three ways:

1. machines of the same kind must agree exactly;
2. machines of different kinds are compared within a tolerance, but only for
   `map` jobs;
3. otherwise the job's own check decides, for example by measuring the quality
   of the network on pictures it has never seen.

`scripts/compare-machines.sh` repeats the measurement, also between a processor
and a GPU.

**Comparing results finds every kind of cheater.** A worker that nobody knows
joins a simulated job of 12 or 20 units. The table shows how many were found out
of 20, each in a job of its own:

| What the worker does | Same kind of machine | Another kind, with a tolerance | Another kind, with only the job's check |
|---|---|---|---|
| Invents the result | 20 | 20 | 20 |
| Returns what it received | 20 | 20 | 20 |
| Does half of the work | 20 | 20 | 0 |
| Adds a little noise | 20 | 20 | 0 |
| Works honestly | 0 | 0 | 0 |

A cheater of the same kind had received 2 units on average when it was found.
The last column shows the limit of a check that only asks whether training
helped: it stops what does harm, not who works less. We also tried a real U-Net
on two nodes with real containers. A node that secretly trained for half of the
steps was found at the first comparison, and the results of an honest one were
identical to ours, bit by bit.

**Checking costs less and less.** This is how many units of an honest worker
are repeated by someone else:

| Units it has done | Repeated |
|---|---|
| 10 | 6 (58%) |
| 100 | 22 (22%) |
| 1000 | 75 (7.5%) |
| 10000 | 242 (2.4%) |

Patience does not pay for a cheater either. After 100 honest units, one that
starts to lie gets away with about 7 before it is found. Then it loses its good
name, and all the credit it has not spent yet.

**A machine is shared in proportion to the work done for it.** Two simulated
nodes work for a third one, the first three times as fast as the second. Then
both of them and a newcomer send it more jobs than it can run:

| Node | Part of the work it did before | Part of the machine it gets |
|---|---|---|
| Generous | 75% | 70% |
| Modest | 25% | 25% |
| Newcomer | 0% | 5% |

Once the debts are paid back, all three get the same.

To repeat these three measurements:

    cargo test --test simulated measure -- --ignored --nocapture --test-threads 1

**The loss of an honest training goes up now and then.** Over 33 rounds of the
U-Net it never grew by more than 6% in a round, so its check accepts up to 25%.
The first round is different: made-up weights are about as good as a network
that has learned nothing, so there the loss must at least halve.

**Being ready for a crash costs milliseconds.** A result only counts as done
once it is on the disk for good. For a small file this takes 3 milliseconds, 2
of them to write it down in the diary, and for a file of 200 MB a tenth of a
second. When we killed the node in the third round of a U-Net training and
started it again, the network came out the same, bit by bit, as without the
crash.

**Bringing libraries costs seconds, once.** All units, rounds and machines use
the same files:

| Libraries | With all that they need | Time to get them |
|---|---|---|
| `timm` and `einops` | 14 packages, 1592 files, 47 MB | 7 seconds |
| `transformers` | 28 packages, 8490 files, 202 MB | 15 seconds |

A second job with the same libraries has them at once. pip also compiles them
for Python, which would otherwise happen again in every unit: importing `sympy`
takes 0.2 seconds instead of 1.

At first, when three units with `transformers` started together on another
machine, each of them asked for all the files, and 608 MB travelled. Now the
first one gets them for all: 207 MB.

**Rounds cost time, not quality.** We trained the YOLO in `examples/yolo` for 30
epochs on 480 pictures, in different ways. `mAP50` goes from 0 to 1:

| Who trains | mAP50 | Time |
|---|---|---|
| One machine, all at once | 0.97 | 210 seconds |
| One machine, in 6 rounds | 0.97 | 228 seconds |
| Two machines, in 6 rounds with half of the pictures each | 0.62 | 131 seconds |
| One of these two, without the other | 0.57 | 131 seconds |

Every round starts PyTorch again, prepares the pictures and measures the
network, which takes 3 seconds here. The last two lines show how little a small
training gains from a second machine: averaging two networks helps much less than
doing twice as many steps. Both nodes ran on this laptop, so the time is that of
one of them by itself.

In an honest training, mAP50 can also fall for a while: here by up to 0.22 in one
epoch. So the check of this example accepts 0.3.

## Still to try on a GPU

Everything above was measured on processors. On a machine with an NVIDIA GPU,
these are the first things to look at:

1. `mulo start` says that the image is ready on `cuda`. If not, it says why.
2. A training sent from another machine says `started (cuda)`, and the network
   it returns passes the check in `check.py`.
3. An inference that both a GPU and a processor work on accuses neither. If it
   does, they differ by more than the `tolerance` in `infer.toml`, which is too
   strict.
4. `scripts/compare-machines.sh` shows how far training drifts apart between the
   two. We expect about as much as between two different processors.
5. `examples/yolo` trains too. There, ultralytics keeps the weights in another
   order in memory, which we could only imitate, and reads the pictures with
   several processes.

## Not in this version

The Internet, unknown nodes (they need stronger isolation, such as gVisor),
credit shared between more than two nodes, Windows and macOS, images brought by
jobs, networks split across machines, sending each machine only the part of the
data that it needs, and using the page from another device.
