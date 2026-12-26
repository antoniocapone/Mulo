# Merit

When several people want the same machine, who goes first? In eMule, those who
had given more. Mulo keeps the idea, but computing power is harder to count than
files, and a little harder to share.

## What work is worth

One *credit* is the work of a billion multiplications. Every machine measures its
own speed with a small training. The work of a unit is then

    work = time × speed of the machine

All the units of a job are worth the same: the middle one of what they took. So
a slow machine does not earn more by taking longer.

Machines say by themselves how fast they are. But once the requester has done a
unit of the job on its own machine, only its own measures count, and nobody gains
anything by exaggerating.

## What we owe

Every node has an account for each of the others, and nobody else can write
there:

    what we owe a node = what it did for us − what it has used here

The first number is the work that we have accepted, once nobody is going to
[check it](checking.md) any more. The second is measured by our own queue,
whatever came out of that work. So there is no score that is the same for
everyone, and nothing to forge.

## How a busy machine is shared

Our own jobs always come first. Among the others, everyone who is waiting gets a
part of the machine that depends on how much of our debt is theirs:

    weight = part of the debt + 0.05
    share  = weight / sum of the weights of all who are waiting

The 0.05 is for newcomers. We owe them nothing yet, and without it they would
wait forever. Say that three requesters have given us 300, 100 and 0 credits:

| | The first | The second | The newcomer |
|---|---|---|---|
| What they gave | 300 | 100 | 0 |
| Part of the debt | 0.75 | 0.25 | 0 |
| Weight | 0.80 | 0.30 | 0.05 |
| **Share** | **70%** | **26%** | **4%** |

eMule's own formula stops growing at ten times the normal priority. There,
whoever gave 300 would get no more than whoever gave 100:

![With eMule's formula the first two get 48% each and the newcomer 5%. With Mulo's they get 70%, 26% and 4%.](shares.svg)

To give out the machine in these proportions, picture a road along which
requesters move while they use it. The larger the share of a requester, the more
slowly it moves, and the next turn goes to whoever is furthest behind. This way
they all advance together, and those that move slowly use the machine more.
Operating systems share processors in the same way, and there this is called
[stride scheduling](https://dspace.mit.edu/handle/1721.1/149244).

Whoever uses the machine is also being paid back, so the shares change as the
work goes on. Once we owe nothing to anyone, everyone gets the same.

## Friends of friends

Say that we owe the laptop 100 credits, and that the laptop owes 100 to the pc.
The pc has never worked for us, but it has helped someone who has. It would not
be fair to treat it like a stranger, so here it counts as if we owed it 50:

| Who is waiting | Without counting friends | As it is |
|---|---|---|
| The laptop | 91% | 62% |
| The pc | 4% | 33% |
| A newcomer | 4% | 4% |

Work for a friend counts half as much as work for us. That is a choice: whoever
works for us should come first. Two rules keep it safe:

- **A friend can only give away what we owe it.** All those that it owes get at
  most half of that together, and once they have used it, it is gone. So whoever
  invents debts gives away its own credit, and whoever invents nodes gains
  nothing, because nobody owes them anything.
- **Nobody can take credit away from others.** What a node has earned with us
  counts in full, whatever the others say.

## Receipts

Friends have to know what the others owe. So a requester signs a receipt for all
the work that it accepts, and shows its receipts to those that it trusts. Each
one has a number and names the one before it, so if one is hidden or changed the
others notice. A receipt says who worked for whom, how much and on which day,
but not what the work was about.

This is what a blockchain does too. But a blockchain also makes everyone agree on
one list, which is slow and hard. Here every node only decides about its own
machine, so nobody has to agree with anyone.
[ConTrib](https://repository.tudelft.nl/record/uuid:8d215977-e879-4697-a545-1192765dcb47),
from the university of Delft, is built in a similar way.

## What does not pay

| Someone who | Gets |
|---|---|
| takes longer than necessary | the same as the others, because all units of a job are worth the same |
| says that its machine is faster than it is | nothing for it, once the requester has done a unit of that job itself |
| gives a wrong result | nothing any more: it loses all the credit that it has not spent |
| stays away to save up turns | nothing for it: it starts again from where the others are |
| takes its machine back in the middle of a unit | nothing for that unit, but nobody holds it against its owner |
| hides a debt behind an old backup | nothing for it: friends keep the larger of what it says and what they knew |

One gap remains. If the requester's own machine never does a unit of the job, for
example because the job needs a graphics card that it does not have, nobody
notices who exaggerates their speed.
