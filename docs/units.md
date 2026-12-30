# Work units and rounds

All that Mulo does is made of one building block, the *work unit*: a container
that reads files and writes files.

| Inside the container | Content |
|---|---|
| `/job` (read only) | The job's scripts |
| `/in` (read only) | Its inputs, and the state left by the previous round |
| `/libraries` (read only) | The libraries that the job brings |
| `/out` | Where results go |
| `MULO_UNIT`, `MULO_UNITS`, `MULO_ROUND`, `MULO_SEED`, `MULO_DEVICE` | Which piece to do, and whether on `cpu` or `cuda` |

A node never knows what a unit computes. Any program that reads `/in` and writes
`/out` is a valid job. This is why every kind of neural network works, with any
library, and why training and using a network are the same thing to Mulo.

## Two ways to split a job

**Independent units.** Often the pieces of a job do not need each other: finding
what is in a thousand pictures, or trying four settings of the same training.
Every unit does its piece, whoever is free takes the next one, and the results
are put side by side.

**Rounds.** A training is different. Each step starts from the weights that the
one before has left, so nobody can do the hundredth step before the first. Mulo
cuts such a chain into rounds. A unit does many steps, and saves a *state*: the
weights, and what else the training has to remember. The next round starts from
there, on the same machine or on another.

![Three units start from the same state. Each learns from different data, and the average of what they arrive at is the state from which the next round starts.](rounds.svg)

With one unit in each round, this is an ordinary training that saves a
checkpoint now and then. One machine at a time does the whole of it, and the
others are free for the next training. With more units, all of them start from
the same state, each learns from different data, and Mulo averages the states
that they arrive at.

The scripts are the same in both cases. So the manifest only proposes a number of
units, and whoever sends the job [can choose another](manifest.md#how-to-split-it).

## Why the average makes sense

    next state = (state of unit 0 + state of unit 1 + …) / number of units

The average of two networks is usually worth nothing. There are many ways to
write the same skill into weights, because the parts of a network can swap their
places. So two networks that both work, but learned separately, may cancel each
other out.

It is another matter if they start from the same state and do not go far from
it. Then each weight still means the same in both, and the average keeps what
they have in common. The authors of
[federated averaging](https://arxiv.org/abs/1602.05629), who made this idea
known, compared the two cases: networks with different beginnings gave a bad
average, and networks with the same beginning a good one. This is why all the
units of a round get the same state, and why in the first round, where there is
none, they must all use the same seed.

An average does not add steps up. Two units of 100 steps are not 200 steps, but
100 that have seen more data, and with little data that brings little:
[we measured it](measurements.md#units-and-rounds) with a small training.
[How to write a job](manifest.md#how-to-split-it) says when it pays.

## What rounds are good for on a single machine

- **Little is lost.** After a crash, a training goes on from its last whole
  round.
- **Machines can come and go.** If one is switched off, or its owner takes it
  back, another one does that round again. If a much faster one arrives, the
  training [moves there](share.md#choose-where-a-job-goes) for the next round.
- **It does not need whoever sent it.** The machine that does a training on its own
  can [go on with the next rounds](share.md#switch-your-machine-off) while the one
  that sent it is switched off.
- **Mistakes are found early.** What a round leaves is checked before the next
  one starts from it.

There is a price: every round starts a new container, which takes over a second
with PyTorch. So a unit should last at least half a minute.

## Files that travel only once

A file is known by its hash, and not by its name or by the job that it belongs
to. A worker only asks for those that it does not have. So however many units,
rounds and jobs need a file, it travels to a machine once.

Without being told, a node cannot know which files a unit is going to read. If
the author of a job says [which data to divide](manifest.md#its-data), every
machine receives only what its units need. In a training, each unit then goes
back to the machine that already has its part.
