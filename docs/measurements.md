# Measurements

What we measured on the way, and what nobody has tried yet. Everything ran on the
same laptop (Intel i5-13420H), with the U-Net in
[examples/unet](../examples/unet) if we do not say otherwise. What we call a real pc is
another computer, with an NVIDIA RTX 5060 Ti of 16 GB, at the other end of a cable.

## Units and rounds

**Starting a container costs 0.2 seconds, or 1.3 with PyTorch.** A work unit
should last at least half a minute, so that this stays below 5%.

**Being ready for a crash costs milliseconds.** A result only counts as done
once it is on the disk for good. For a small file this takes 3 milliseconds, 2
of them to write it down in the diary, and for a file of 200 MB a tenth of a
second. When we killed the node in the third round of a U-Net training and
started it again, the network came out the same, bit by bit, as without the
crash.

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
training gains from a second machine: averaging two networks helps much less
than doing twice as many steps. Both nodes ran on this laptop, so the time is
that of one of them by itself.

In an honest training, mAP50 can also fall for a while: here by up to 0.22 in
one epoch. So the check of this example accepts 0.3.

**A machine receives only what its units read**, if the author of the job says
what to divide. Two real nodes share 67 MB of data, in 16 files. This is what
reaches the one that has not sent the job:

| Job | Every unit gets all the data | The units divide them |
|---|---|---|
| 4 independent units, of which it does two or three | 69 MB | 34 MB |
| A training of 5 rounds, with a unit for each machine | 69 MB | 34 MB |

In the training everything travels in the first round, because later each unit
goes back to the machine that already has its files.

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

## Several trainings at once

**A fast machine does one training after the other.** Simulated machines get
trainings that take 2 seconds on the fast ones. Mulo used to look for a machine
again in every round of each job, without thinking of the others. Now it plans all
of them together:

| Trainings | Machines | Done after, before | Now |
|---|---|---|---|
| 3 | A laptop, and a pc 20 times faster | 4.0, 4.9 and 12.7 seconds | 2.0, 4.1 and 6.1 seconds |
| 4, sent to the pc | The same | 6.6, 7.1, 7.6 and 8.1 seconds | 2.0, 4.0, 6.1 and 8.1 seconds |
| 3 | Three, as fast as each other | 3.2 seconds each | 2.0 seconds each |

In the first row, one of the trainings had begun on the laptop, and then the pc
had nothing to do for almost 6 seconds. In the second one they took turns, so
even the first was done only when most of the work was. In the third one they
jumped from one machine to another, and lost time in every round.

**Side by side, trainings slow each other down.** Each round of the U-Net in the
examples uses two processors. The laptop has twelve, and still it needs more time
for rounds that run together:

| Rounds at the same time | Seconds until they are done |
|---|---|
| 1 | 7.2 |
| 2 | 10.5 |
| 3 | 15.3 |

So Mulo expects that each neighbour makes a round last longer by half of its time.
It looks for a free machine first, unless a busy one would still be faster.

**A mistake shows up at once, although others come first.** A training of 200 rounds
occupied the pc, and behind it the laptop sent another one, with a mistake in its
command. The laptop tried it meanwhile, and said what was wrong after 7 seconds.
Before, this would have come out at the end of the 200 rounds.

**A training that moves loses only a part of a round.** Two nodes on the laptop
trained this U-Net, and in the middle of its third round we moved it from one to
the other. The round began again there 0.1 seconds after the command, and the last
network was the same as without the move, bit by bit.

## While the requester is away

**The pc goes on alone, and nothing is different in the end.** The laptop sent
trainings to the real pc, and its node was stopped in the middle of one. When it
was back, it collected them all:

| What happened | What the laptop found |
|---|---|
| The laptop left in round 2 or 3 of 9 | All 9 rounds, and the same network as without the interruption, bit by bit |
| The node of the pc was killed as well, in the middle of a round | The same: only the running round was done again |
| Three trainings were waiting, the laptop left, and the node of the pc was killed | All three, done in the order in which they were sent |

Before, the pc threw the running round away after 15 seconds and then waited, so an
absence of 30 seconds cost about as much.

## Checking results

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

[Checking results](checking.md#when-honest-machines-disagree) says what follows from
these two. `scripts/compare-machines.sh` repeats the measurement, also between a processor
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

**The loss of an honest training goes up now and then.** Over 33 rounds of the
U-Net it never grew by more than 6% in a round, so its check accepts up to 25%.
The first round is different: made-up weights are about as good as a network
that has learned nothing, so there the loss must at least halve.

## Merit

**A machine is shared in proportion to the work done for it.** Two simulated
nodes work for a third one, the first three times as fast as the second. Then
both of them and a newcomer send it more jobs than it can run:

| Node | Part of the work it did before | Part of the machine it gets |
|---|---|---|
| Generous | 75% | 70% |
| Modest | 25% | 25% |
| Newcomer | 0% | 5% |

Once the debts are paid back, all three get the same.

**Whoever helps a friend is not a newcomer.** A simulated machine owes something
to a friend, and the friend owes as much to a helper. Then both of them and a
newcomer send the machine more jobs than it can run:

| Node | Credit between two nodes only | Work for friends counts half |
|---|---|---|
| Friend | 91% | 63% |
| Helper | 4% | 32% |
| Newcomer | 4% | 4% |

The first column is what the old rule gives by calculation, and the second one
is measured. That work for friends counts half is a choice of ours: whoever
works for us should come first.

To repeat the measurements about several trainings, cheaters, checks and merit:

    cargo test --test simulated measure -- --ignored --nocapture --test-threads 1

## Machines and network

**A machine is free again when its owner said.** Two real nodes work on the same
job, and the owner of one of them wants the machine back:

| What the owner does | Before | Now |
|---|---|---|
| Asks for it in 2 seconds | The unit went on to its end, which could take an hour | The unit stops after 2 seconds, and its container is gone 0.2 seconds later |
| Stops the node, while the other one was already repeating its unit | The node seemed to have failed twice, and the unit began again: 33 seconds for the job | Nobody is blamed, and the other one goes on: 25 seconds |

The notice has to come from the owner. A program that is told that the computer
is about to be switched off can delay it by 5 seconds at most on this laptop.

**The speed that Mulo shows is close to the real one.** Two nodes on the same
computer send files over a line that we slowed down on purpose. The last column
counts every byte that crossed the line, including what the protocols add:

| Line | Files | The sender shows | The receiver shows | On the line |
|---|---|---|---|---|
| 8 Mbit/s | 16 MB | 0.9 MB/s | 0.9 MB/s | 0.9 MB/s |
| 100 Mbit/s | 100 MB | 11 MB/s | 11 MB/s | 12 MB/s |
| 1000 Mbit/s | 100 MB | 114 MB/s | 113 MB/s | 116 MB/s |
| 1000 Mbit/s | 8 MB | 130 MB/s | 113 MB/s | 113 MB/s |
| No limit | 32 MB | 237 MB/s | 237 MB/s | 247 MB/s |

The fourth row is the worst case: when little is sent, the bytes that only fill
the buffers of the sender still count too much. Less than 4 MB say nothing about
the line, so then no speed is shown.

A job used to say that a unit had started when its files had only begun to
travel. In the first two rows, that was 17 and 8 seconds too early.

**A test of the line takes two or three seconds.** This is what `mulo speed` finds
out about the same lines, next to what a plain connection carries:

| Line | To the other machine | From it | Plain connection | The test takes |
|---|---|---|---|---|
| 8 Mbit/s | 0.93 MB/s | 0.93 MB/s | 0.91 MB/s | 3.0 seconds |
| 100 Mbit/s | 12 MB/s | 11 MB/s | 11 MB/s | 1.8 seconds |
| 1000 Mbit/s | 113 MB/s | 113 MB/s | 114 MB/s | 2.4 seconds |

**Hours of accidents lose nothing.** Two nodes sent each other one job after the
other, in real containers, while things went wrong on purpose. We killed nodes,
froze them for up to 35 seconds, pulled out the cable between them, killed
containers and took machines back. From the third trial on, we also damaged the
disks of the nodes that we killed. Whatever happened, a job had to give exactly
the same files as when nothing does:

| Trial | Jobs | Of these, disturbed | What it found |
|---|---|---|---|
| The first, 2 hours | 381 | 307 | The next job waited forever, although both machines were fine |
| The second, 6 hours | 1046 | 736 | In one job a machine seemed to fail, although it was fine. The job did not suffer |
| The third, 10 hours | 1684 | 1275 | A node took an old result for a new one, although its disk had damaged it. After a crash, a container that nobody would ever start was left behind |
| The fourth, 10 hours | 1744 | 1351 | Nothing |
| The fifth, 8 hours, with machines that leave | 789 | 698 | Nothing |

All these mistakes are corrected. The third trial found the first of its two
after 29 jobs and began again, so the table counts from there. Some jobs were
made to fail, and they did. The results of the other 4928 were all correct. One
node ran for five hours without a restart, and never held more than 102 MB of
memory.

The container took nine hours to appear, because it needs bad luck: the node has
to crash while Docker is creating a container, and to be back before Docker has
finished. In the fourth trial we aimed at this moment 202 times, and nothing was
left behind.

In the fifth trial, a machine sent one or two whole trainings to the other one and then
left: it was stopped, killed, frozen or cut off, for up to 100 seconds. This happened to
373 trainings. In 20 of the 274 absences the machine that worked alone was killed too.
Every network was the same as without all this, bit by bit, and nothing was left behind
on the other machine.

The fourth trial also had an accident that nobody had planned: the computer went to
sleep for twelve hours in the middle of a job. When it woke up, the job went on,
and its results were right.

**Damage does not spread.** Disks break, programs have mistakes, and some people
mean harm. So we damaged at random what a node hears and what it keeps, every
time in another way:

| What we damaged | How many times | What it found |
|---|---|---|
| What two nodes that trust each other say, and the results of units | 360,000 | One machine could stop the job of another, with a name that no disk accepts or a state that cannot be averaged |
| What anyone can send to a node, to its page and to its commands | 180,000 | Nothing. But if its owner sent it an endless file as a manifest, a node filled the memory of the laptop |
| The files of a node, and its backups | 12,000 | With one wrong bit in its key, a node came back as another one, without friends and credit. Files that the disk had damaged were used as if they were fine |

These mistakes are corrected. The tests repeat a part of the first row and of
the last one at every push.

To notice damage, a node reads what it had kept from before it started, the
first time that somebody needs it. This laptop reads 2 GB per second.

## Installing it

**Mulo takes Docker, a file of 11 MB and one command.** It used to take Rust, a
C compiler and a copy of the repository as well, and 2 and a half minutes to
compile. Now the node runs 5 seconds after `./mulo install`, plus the time to
download the 300 MB of the image.

We followed the guide in clean containers of Ubuntu 22.04, Ubuntu 24.04 and
Debian 13, which have neither Rust nor Python. All three trained the same
network, bit by bit. Containers have no systemd, so there we used `mulo start`,
and tried `mulo install` on the laptop, for a person who did not exist before.

On Ubuntu 22.04, a program built on this laptop printed a warning at every
command. Built on Ubuntu 22.04, it printed none on any of the three.

**Inside Windows, a browser seems to be nobody.** We gave a real node the kernel
name and the network rules of WSL2, and opened its page from the other side:

| The network of Linux | What Linux says of a browser in Windows | Before | Now |
|---|---|---|---|
| Shared with Windows | It does not know it | Refused | The page opens |
| Behind Windows, as by default | It belongs to root | Refused | The page opens |

Someone else with an account in that Linux is still refused. On a Linux without
Windows nothing has changed: whoever is in this table is refused.

With the firewall that WSL2 sets up, such a node and one on Linux also found
each other, and each ran a job of the other. By default they could not, and we
had to give the address of the second to the first.

## Still to try on Windows

All the rest, because no real Windows was at hand. [windows.md](windows.md) says
what to look at first.

## On a GPU

**A GPU is worth the trip.** For this small U-Net, the real pc with its GPU is 65 times
as fast as the laptop. The cable between them carries 111 MB per second.

**A GPU and a processor agree when they infer.** The same network looked at 256 pictures
on the pc and on the laptop. Of their million pixels, 2 were different, well within the
`tolerance` of `infer.toml`.

**They do not agree when they train.** This is the table from above, for the processor and
the GPU of the real pc:

| Steps | How far apart | Overlap on the processor | On the GPU |
|---|---|---|---|
| 1 | 0.19 | 0.044 | 0.045 |
| 10 | 0.17 | 0.000 | 0.000 |
| 100 | 0.65 | 0.848 | 0.856 |

After a hundred steps this is no more than between two processors, and the networks are
equally good. But here the difference is there from the first step.

**A full GPU is left alone.** While another program held 9 GB of the 16, a job that asked for
10 did not start. It began by itself when the program had ended, and said that it had taken
6.2 GB. Its script had asked PyTorch for 6: the rest is what PyTorch and the driver need for
themselves.

## Still to try on a GPU

- `examples/yolo`. There, ultralytics keeps the weights in another order in memory, which we
  could only imitate, and reads the pictures with several processes.
- Hours of work, and several trainings on the same GPU.
