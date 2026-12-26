# The idea

Most computers do next to nothing for most of the day. But whoever trains a
neural network wants, for a few hours, more than their own computer can give. If
the machines of some friends helped each other, everyone would have more when
they need it, and nobody would have to rent anything.

eMule did this with files, in 2002. People gave what they could, and those who
gave more waited less. Mulo does it with computing power, and takes three things
from there:

- **No centre.** There is no server, and nobody to sign up with. All machines
  run the same program, the *node*. A node that sends a job is called a
  *requester*, and one that does the work of others a *worker*. Every node is
  both.
- **Everyone decides for themselves** how much to lend, to whom, and when.
- **Whoever gives more gets more.**

## Why it is harder than with files

| The question | With files | With computing power |
|---|---|---|
| Can many help at once? | Every piece of a file can come from someone else | A training is a chain of steps, and each of them needs the one before |
| Is what I got right? | Its hash says so, and is known from the start | If we knew the right result, we would not ask for it |
| How much did I give? | So many megabytes | An hour of a fast machine is worth more than an hour of a slow one |
| Can it harm me to give? | Sending a file harms nobody | Whoever lends a machine runs programs that others wrote |

The next four pages answer these questions, in this order:
[Work units and rounds](units.md), [Checking results](checking.md),
[Merit](merit.md) and [Safety](safety.md).

## A job from beginning to end

![The laptop sends work units to the pc and to the tablet, gets back their results, and signs receipts for them. There is no server.](network.svg)

1. **You send a job to the node on your own computer.** From then on that node
   takes care of it. Nobody else coordinates anything.
2. **The node splits the job into work units.** It asks the machines of your
   friends for a turn, and each of them says when it is ready.
3. **Every worker receives a unit**, with the files that it is missing, and runs
   it in a closed container.
4. **The results come back.** Some units are done twice, by two machines that do
   not know it, and the results are compared.
5. **Your node signs a receipt for the work that it accepts.** When the owner of
   that worker sends a job of their own, your machine remembers.

## Next to other systems

| | eMule | BitTorrent | BOINC | Mulo |
|---|---|---|---|---|
| What is shared | Files | Files | Computing power | Computing power |
| Who can ask for it | Everyone | Everyone | Projects that have a server | Everyone |
| What giving more brings | A shorter wait, down to a tenth | More from those that one is giving to now | Points, which show how much one has given | A larger part of the machines that one has helped |
| Who keeps the accounts | Whoever owes | Both sides, while they exchange | The server of the project | Whoever owes, and their friends can read them |
| How mistakes are found | With hashes | With hashes | Some work is done twice | Some work is done twice |

To know more about them, there are good descriptions of
[eMule](https://en.wikipedia.org/wiki/EMule),
[BitTorrent](https://www.cs.princeton.edu/courses/archive/fall14/cos561/papers/BitTorrent03.pdf)
and [BOINC](https://arxiv.org/abs/1903.01699).

## What not to expect

- **One training does not get faster** if it is split between a fast graphics
  card and a slow laptop. The gain is using the graphics card from any machine,
  and spreading work that is independent.
- **It does not work with strangers.** This version is for machines on the same
  network, whose owners trust each other. [Safety](safety.md) says why.

[Decisions](decisions.md) has the reasons behind the rest, and what is still missing.
