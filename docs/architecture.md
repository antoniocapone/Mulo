# How the code works

This page follows one job through the code, from the command that sends it to
its results. Read it with the source next to you: every step names the file to
open. [plan.md](plan.md) explains why things are done this way.

## The words

| Word | Meaning |
|---|---|
| node | The program running on one machine, started with `mulo start` |
| requester | A node that sends a job |
| worker | A node that lends its machine. Every node is both |
| job | What a manifest such as `examples/unet/train.toml` describes |
| work unit | A piece of a job: one run of its program, in one container |
| round | A set of units that start from the same state |
| state | What one round leaves to the next, such as a network's weights |
| turn | Permission to run one unit on a worker |
| peer | Another node nearby. It is only used if both owners trust each other |

## Following a job

    mulo submit examples/unet/train.toml

**1. The command meets the node.** [main.rs](../src/main.rs) reads the command
and passes it on, because the work is done by the node that is already running.
They talk through a socket file, see [control.rs](../src/control.rs). If you
press Ctrl-C the socket closes, and the node cancels the job.

**2. The manifest becomes files.** [job.rs](../src/job.rs) reads the manifest
and lists the job's scripts and inputs. They are copied to the store,
[store.rs](../src/store.rs), which names each file after its content. From here
on a file is known by its hash, and nobody ever needs the same one twice.

**3. The job becomes units, and the scheduler runs them.**
[submit.rs](../src/submit.rs) goes through the job one round after the other.
`run_round` in [scheduler.rs](../src/scheduler.rs) is the heart of the program:
it asks the workers for turns, hands out the units of a round, and collects
what comes back. [round.rs](../src/round.rs) only keeps the books: which units
are done, running or still to do.

**4. Requester and worker talk.** There is one conversation for each unit.
[requester.rs](../src/requester.rs) is our side, [worker.rs](../src/worker.rs)
is the other, and [protocol.rs](../src/net/protocol.rs) holds what they can
say. [protocol.md](protocol.md) shows a whole conversation.

`talk_to` in [node.rs](../src/node.rs) opens the conversation. The machine that
sent the job is a worker too, and is spoken to in the same way, only through
memory instead of the network.

**5. The worker's queue gives turns.** [queue.rs](../src/queue.rs) knows how
much of the machine its owner lends ([settings.rs](../src/settings.rs)) and how
much is in use. A requester waits there until it is its turn.

**6. The unit runs.** [docker.rs](../src/runner/docker.rs) starts a container
that sees nothing but its inputs, follows what it prints, and stops it if it
breaks a limit. What it leaves in `/out` goes through
[results.rs](../src/results.rs), which only lets plain data pass.

**7. The results come back, and are checked.** The requester fetches the files
it does not have. The next section explains how it knows that they are right.

**8. The round ends.** Back in `submit.rs`, [reduce.rs](../src/reduce.rs)
averages the states of all units into the one that the next round starts from.
The rest is saved in the results folder.

## Checking the others

A worker could return anything, by mistake or to save effort. Our own machine
is the only one we take at its word.

**Second opinions.** When the scheduler gives a unit to another worker, it
decides in secret whether someone else will run it too.
`chance_of_repeating` in [verify.rs](../src/verify.rs) says how often: always
for a newcomer, then less and less as its results are confirmed.
[audit.rs](../src/audit.rs) keeps the books of these units, and its `judge`
compares the results with the help of [compare.rs](../src/compare.rs):

| The results | What follows |
|---|---|
| Agree | Both workers have one more confirmed result |
| Differ | The unit runs once more, and the largest group that agrees is right. The scheduler stops using whoever was wrong, and its other units are done again |
| Differ every time, even on our own machine | The job itself is not repeatable. Nobody is accused, and the scheduler stops comparing |

Only machines of the same kind are compared, unless the job has a tolerance. The
ledger remembers how many results of each node were confirmed since its last
wrong one.

**The job's own check.** The author of a job can also write a program that looks
at every result. `find_fault` in `verify.rs` runs it as one more unit, on our
own machine.

What this cannot do: two workers that agree to lie in the same way are believed,
and what a liar did in the earlier rounds of a training stays there.

## Finding the other machines

[discovery.rs](../src/net/discovery.rs) announces this node on the local
network and listens for others. What it hears proves nothing, so it is only
used to know where to call.

[net/mod.rs](../src/net/mod.rs) keeps a connection open with every node that
our owner trusts, as recorded in [ledger.rs](../src/ledger.rs). The connection
proves who is on the other side. `serve` then waits for the other node to start
conversations, and hands each one to `worker.rs`.

## Stopping

There is no code that cancels a job step by step. Everything a job started is
owned by its scheduler, so dropping the scheduler drops it all: conversations
close, and each worker that notices drops its container. The same happens when
a worker disappears, seen from the other side.

This is why several types have a `Drop` with a purpose: `Container` removes
itself, `Turn` frees its part of the machine, `Reservation` lets the store
delete files again.

## When something goes wrong

| What happens | What the scheduler does |
|---|---|
| A worker disappears | Its unit goes back to the ones still to do |
| A worker fails twice in a row | It gets no more units of this job |
| A worker gives a wrong result | The same, and its unconfirmed units are done again |
| A unit fails | It is tried once more, then the job stops and says why |
| A worker cannot run the job, for example because it lends too little memory | It is left out, and the reason is shown |
| Nobody can run the job | It waits for another node to arrive |

A machine that loses power cannot say goodbye. It counts as gone after 15
seconds of silence.

## What a node keeps on disk

By default in `~/.local/share/mulo`, which only its owner can read:

| Name | Content |
|---|---|
| `identity.key` | The secret key that proves who this node is |
| `settings.toml` | What the owner lends |
| `ledger.sqlite` | The nodes that the owner trusts, and how reliable they have been |
| `files/` | The store. The files used least recently are deleted when it is full |
| `units/` | The inputs of the units that are running |
| `speeds.json` | How fast this machine is, measured once for each image |
| `control.sock` | Where commands reach the running node |

## Tests

| Command | What it tries |
|---|---|
| `cargo test --lib` | Each module by itself |
| `cargo test --test simulated` | Whole jobs on several nodes that are really connected, but only pretend to compute, thanks to [fake.rs](../src/runner/fake.rs). Some of them cheat |
| `cargo test --test local -- --ignored` | Real containers: the U-Net, the limits, and what a unit is not allowed to do |
