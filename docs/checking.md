# Checking results

Whoever downloads a file can check it, because its hash is known from the start.
The result of a computation has no such hash. And a worker may give a wrong one,
because something is broken, or to be paid for work that it has not done.

## The same work, twice

Only one check works for every program: doing the work again. So Mulo also gives
some units to a second machine, and compares the two results. Nobody tells the
workers which units these are. If the results agree, both workers have one more
*confirmed* result. If they differ, someone does the unit once more, and the
largest group that agrees is right.

Doing everything twice would waste half of the computing power. So the better we
know a worker, the less it is checked:

    chance that a unit is done again = 3 / (3 + confirmed results)

![The chance falls quickly at first and then slowly: always for a newcomer, one unit in two after 3 confirmed results, one in ten after 27.](repeating.svg)

One wrong result is enough to lose the good name: the count starts again from
zero.

## What it costs

The count only grows when a unit is done again. So the checks become rarer and
rarer, but they never end. Out of the first *n* units of an honest worker, about

    √(6n + 9) − 3

are done again: 22 of the first 100, 75 of the first 1000, 242 of the first
10,000. A hundred times as much work only takes eleven times as many checks.

## Why patience does not pay

A worker could be honest for a long time, and begin to lie once it is hardly
checked any more. After *n* honest units, it gets away with about

    √(6n + 9) / 3 − 1

lies before one is found: 7 after 100 honest units, 25 after 1000. But then it
loses all the credit that it has not spent yet, which can be that of all its *n*
units. For every *n* this is more than it has gained. Waiting longer makes it
worse: the gain grows like the square root of the work, and what is at stake
grows like the work itself.

Only a worker that has just spent all its credit has little to lose. It still
loses its good name, and the job goes on without it.

## When honest machines disagree

With the same data and the same seed, a program gives the same result bit by
bit, but only on the same kind of machine. Processors of different kinds round
numbers in slightly different ways, and a training makes the difference grow at
every step. [After 100 steps](measurements.md#checking-results) the weights of two honest
machines cannot be compared any more, even though the networks are equally good. So
there are three ways to check a result:

1. machines of the same kind must agree exactly;
2. machines of different kinds are compared within a tolerance, but only for
   independent units, because there the difference does not grow;
3. otherwise the job's own check decides, for example by measuring how good the
   network is on pictures that it has never seen.

[How to write a job](manifest.md#how-to-know-that-results-are-right) says what
its author has to do for this.

## What it does not find

- **Two workers that agree to lie in the same way.** They confirm each other.
- **Whoever has worked while you were away.** Nobody gives a second opinion on [those
  rounds](share.md#switch-your-machine-off), so there is only the job's own check.
- **Someone who works less without doing harm**, if only the job's own check
  looks at the result. It can tell whether a training has helped, but not how
  many steps were made.
- **What a liar did earlier.** Once it is found, its last results are done again.
  What went into the earlier rounds of a training stays there.

This is one more reason to [trust only people that you know](safety.md).

## Where this comes from

BOINC, which lets volunteers lend their computers to science, also does some work
twice, and less often for a machine that has proved reliable. There this is
called
[adaptive replication](https://github.com/BOINC/boinc/wiki/Adaptive-Replication):
after ten good results in a row, a machine is checked once in as many times as
the results that it got right. Mulo has no server that could keep the count, so
every requester keeps its own.
