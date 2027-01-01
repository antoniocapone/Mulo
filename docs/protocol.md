# What nodes say to each other

## Before the first word

Nodes connect with QUIC, through the `iroh` library. A node is known by its
public key, and the connection proves that whoever answers has the secret key
that goes with it. All traffic is encrypted.

Both must speak the same version of the protocol, which is now `mulo/5`. If they
do not, they cannot connect, and `mulo peers` says to update them.

1. Both nodes call each other, from the same UDP port where they listen (47600
   unless changed). Thanks to this, firewalls take the other's call for an
   answer to ours, and let it in.
2. Whoever is called looks up the caller among the nodes it trusts. If it is
   there, the node opens a stream that says `welcome`. If not, it closes the
   connection with error 1, and tells its owner that someone wants to share.
3. Each node opens a stream where it introduces itself, and does so again
   whenever something changes.

The connection then stays open, and either node can start conversations on it.
Each conversation has a stream of its own, so many go on at the same time.

## An introduction

It says what the node is called, for how long its machine is still lent, how to
wake it, and what it does while others are away:

    {"name": "office pc", "lent_for": "10m",
     "waking": {"cards": ["3c:7c:3f:10:ab:01"], "hours": "22-8"},
     "alone": "24h"}

`lent_for` is `null` if no end is in sight, and `"0s"` if the machine is not
lent now. It is not a time of the day, because the clocks of two machines may
disagree. The code is in [introductions.rs](../src/net/introductions.rs).

`waking` is only there if the owner lets others wake the machine, and has not
taken it back. The other node remembers it, because once the machine is asleep
it can no longer ask. To wake it, it sends the magic packet of Wake-on-LAN to
all machines around: six bytes `ff`, and then 16 times the address of the
network card. Here nothing is encrypted, but all that it says is that address,
which every machine on the same network can see anyway. The code is in
[waking.rs](../src/net/waking.rs).

`alone` is for how long the machine goes on with [a training whose requester is
away](#going-on-without-the-requester). If it is `"never"`, it gets no instructions for
that.

## A whole conversation

Most conversations are about one work unit. The requester opens one for each
unit, and it ends when either side closes it. The code is in
[protocol.rs](../src/net/protocol.rs).

    requester                                 worker

    AskForTurn {what the unit needs}  ─────>  waits in the queue
                                <───────────  YourTurn {device, kind, speed}
    Run {the unit and its files}  ─────────>
                                <───────────  SendFiles [the ones it is missing]
    the files, one after the other  ───────>
                                <───────────  Started
                                              starts the container
                                <───────────  Screen {what is new there}
                                <───────────  Screen {what is new there}
                                <───────────  Ended {results, seconds, memory}
    SendFiles [the ones it is missing]  ───>
                                <───────────  the files, one after the other
    checks the results
    Accept {credits}  ─────────────────────>
    closes

What a unit needs is an image, the names of the libraries that it brings and the
Python that they are for, room for its files, and its limits. The requester only
chooses a unit once it has the turn. So if the units divide the data, it asks
for as much room as the largest part takes.

Units that start together often need the same files. So a worker receives files
for one unit at a time, and then the others are missing little or nothing.

The last answer may take a while, if the requester asks another machine to
repeat the unit. In the meantime the worker is already serving others.

### What a unit prints

A progress bar is a line that does not end for minutes, and changes many times a
second. So a worker does not pass on each letter. It keeps what a terminal would
show, and says what is new there a few times a second:

    {"Screen": {"lost": 0, "lines": ["loss 0.5"], "unfinished": [" 62%|██████▏   |"]}}

`lines` are those that have ended since the last time. The unit can still change
the others, so they replace the ones of before. The worker remembers the last
1000 lines. If a unit prints more in the meantime, the first ones never arrive,
and `lost` says how many they were.

### Other endings

The conversation above is one that goes well. It may also end in another way:

- the worker cannot help: it answers `Refuse {reason}`, and the requester asks
  again after a minute;
- the requester no longer needs the turn: it closes without `Run`;
- the files of other units leave no room for those of this one: the worker says
  `NoRoom` instead of `SendFiles`, and the requester asks again as soon as one
  of its units ends there, or after a minute;
- the owner of the worker takes the machine back: the worker stops the unit and
  says `TakenBack`. There is nothing to send or to pay, and nobody has done
  anything wrong;
- the unit fails: the worker says `Ended {reason}`, and there is nothing to send
  or to pay;
- the results are wrong: the requester says `Refuse {reason}` instead of
  `Accept`.

Either side can also leave at any moment. The other one notices and cleans up:
a worker stops the container, a requester gives the unit to someone else. Only [a
training that can go on by itself](#going-on-without-the-requester) does so. A
node that is stopped says goodbye by closing its connections, so nobody takes it
for one that has failed.

## Going on without the requester

A requester decides about each round of a training. But if one machine at a time
does all of it, the requester also says how it goes on, in case they lose sight
of each other. These instructions come with the unit, and here they are together
with the few other things that matter:

    {"job": "unet-train-5d1c9a02", "round": 3, "run": ["python", "/job/train.py"],
     "errand": {"rounds": 40, "state": "state.safetensors",
                "search": {"goal": "lowest loss", "patience": 10, "since": 0,
                           "best": {"round": 2, "goal": "lowest loss", "value": 0.0595}}}}

This is all that the worker needs: how many rounds there are, which of the results
the next round starts from, and, if the manifest says what makes a round good, when
to stop and which state to keep. The code is in [errands.rs](../src/errands.rs).

If the requester is gone, the worker finishes the round, and does those that
follow in the same way. Whoever closes a conversation without a word about a unit
no longer wants it, but whoever loses the connection may only be asleep. When the
two are connected again, the requester asks for all that it does not have:

    requester                                 worker

    Collect {job, from: 4}  ───────────────>
                                <───────────  StillRunning {round: 9, machine}
                                <───────────  Screen {all that is there}
                                <───────────  Screen {what is new there}
                                <───────────  Rounds [4 to 9, with their results]
    SendFiles [the ones it is missing]  ───>
                                <───────────  the results of round 4
    SendFiles [the one it is missing]  ────>
                                <───────────  what round 4 has printed
    and so on, up to round 9
    checks and saves them
    Accept {credits}  ─────────────────────>  forgets these rounds
    closes

If no round is running, the answer begins with `Rounds`. If it is an empty list,
the next round is for the requester to hand out, as usual. When something went wrong
there, `Rounds` also has the `problem`. The state is only among the results of
the last round and of the best one, because nobody needs the others.

The worker keeps everything on its disk until it hears `Accept`, even if it starts
again. If the connection is lost before, the requester asks again. If the worker hears
`Refuse {reason}`, it forgets the training.

A training may also have to wait for its turn, because others come first on that
machine. The requester then leaves it there in advance, with the unit that it would
begin with:

    LeaveErrand {the unit, its files, how to go on}  >
                                <───────────  SendFiles [the ones it is missing]
    the files  ────────────────────────────>
                                <───────────  ErrandKept

As long as the requester is there, nothing else changes: it still asks for a turn, and
says `Run`. If it is gone, the worker begins by itself. If the files do not fit beside
those of the trainings that are there already, the worker says `NoRoom`.

A job without rounds is left in the same way. Its instructions have no `state`, and its
`rounds` are its units. They come from the worker one after the other, and `divide` says
which files each of them gets.

A job may also need what another job makes, which the same worker keeps. Then some of its
files are not there yet, and the instructions say where they will come from:

    "errand": {"rounds": 4, "divide": ["pictures/*"],
               "awaited": [{"input": "network", "made_by": "unet-train-5d1c9a02",
                            "wanted": "best"}]}

The worker begins it only when the other one is done and nothing has gone wrong. It takes
the files from the folder `best` of those results, as if they were on the disk of the
requester. The best round may have been done before, on another machine. So as long as
someone waits for a training, its own instructions bring the `best` state so far.

When the requester is back, it may not accept what the first job has made, or have
changed something. So in `Collect {job, from, files}` it gives a fingerprint of the files
that the job has to begin with, which [awaited.rs](../src/awaited.rs) makes. If the worker
has begun with others, it says `Refuse`, and the job starts again.

The two may disagree about what is still to do. A job may have been cancelled, or gone
on elsewhere, while they could not talk. And only the requester knows which of its
trainings comes first. So it asks as soon as they are connected, and every time that
this changes:

    ShowErrands  ──────────────────────────>
                                <───────────  Errands [unet-train-5d1c9a02, yolo-77e0b1c4]
    KeepErrands [yolo-77e0b1c4]  ──────────>  forgets the other one
    closes

`KeepErrands` names those that the requester still wants, in the order in which it wants
them.

The code is in [collecting.rs](../src/collecting.rs),
[entrusting.rs](../src/entrusting.rs) and [unwanted.rs](../src/net/unwanted.rs).

## Showing receipts

Work for a friend counts too, so every node wants to know what the others owe.
As soon as two nodes are connected, each of them asks the other for its
receipts. This conversation goes on for as long as the connection:

    reader                                    requester

    ShowReceipts {after: 52}  ─────────────>
                                <───────────  Receipts [number 53, number 54]
                                              signs another one
                                <───────────  Receipts [number 55]

This reader knew number 53 already. It asks for the last one again to see
whether it is still the same. The first answer comes at once, even if there is
nothing to show, and an answer has 100 receipts at most. The code is in
[net/receipts.rs](../src/net/receipts.rs).

## Asking what a machine could do

If only one machine at a time works on a job, it matters which one. So the
requester first asks all of them what they could do for one of its units:

    requester                                 worker

    AskForOffer {what the unit needs}  ────>
                                <───────────  Offer {machine, share, cpus, memory}
    closes

    {"machine": {"device": "cuda", "kind": "a fast one", "speed": 950.5},
     "share": 0.25, "cpus": 8, "memory": "16GB"}

`machine` is what a `YourTurn` would say. `share` is the part of its time, from 0
to 1, in which the machine would work for this requester. It is 1 if there is room
for the unit next to all others. If they have to take turns, it depends on who they
are, and on the [credit](merit.md) of each. `cpus` and `memory` are all that the
machine lends, which says how many such units it could run together.

A machine answers at once, even if it is busy, and promises nothing: the requester
still has to ask for a turn. If it could not run the unit, it says
`Refuse {reason}`, as it would when asked for a turn, and its owner gets to know
which libraries were wanted. The requester asks again after a minute, because by
then others may have come or gone. It also asks when its owner wants to know [where
a job could go](share.md#choose-where-a-job-goes), before sending it. The code is in
[offers.rs](../src/offers.rs).

## Asking how a machine is

When an owner looks at the other machines, the node asks each of them to
describe itself:

    asking                                    asked

    DescribeMachine  ──────────────────────>  measures itself
                                <───────────  Description {what it is, what it lends, now}
    closes

    {"processor": "AMD Ryzen 5 5600X", "gpu": "NVIDIA GeForce RTX 3060, 12 GB",
     "cpus": 12, "memory": "32GB", "lent_cpus": 8, "lent_memory": "16GB", "lends_gpu": true,
     "now": {"processor": 12, "free_memory": "20GB", "gpu": 97, "free_gpu_memory": "4GB",
             "temperature": 71, "units": {"running": 1, "waiting": 0}}}

Whatever the owner of the machine hides is missing from `now`, like whatever
nobody could measure. So the one that asks cannot tell which of the two it is.
The code is in [statistics.rs](../src/statistics.rs).

## Testing the line

When an owner wants to know how fast the line to another machine is, the two
nodes send each other bytes that mean nothing. Whoever receives them asks for
them, and measures how long they take to arrive after the first one:

    asking                                    asked

    TestLine  ─────────────────────────────>  waits until nothing is in the way
                                <───────────  Ready
    SendBytes 1  ──────────────────────────>
                                <───────────  one byte
    and so on: how soon does it answer?
    SendBytes 65536  ──────────────────────>
                                <───────────  so many bytes
    and so on, until the speed is steady
    Measured {speed}  ─────────────────────>
                                <───────────  SendBytes 65536
    so many bytes  ────────────────────────>
                                              and so on, until the speed is steady
                                <───────────  Measured {speed}
    closes

Each time they ask for as much as should arrive in half a second, but not for
more than four times as much as before. Two such measures that differ by less
than 10% are enough, and after 3 seconds any will do. A speed is a number of
bytes per second. The code is in [line.rs](../src/net/line.rs).

A test must not become a nuisance. A node takes part in one at a time, of 10
seconds at most, and then leaves its line alone for as long as the test took. It
answers `Refuse {reason}` if its machine is not lent at the moment, or if the
files of a job are travelling to or from it. If they begin to travel during a
test, it ends at once.

## How it is written

A message is JSON, preceded by its length as a 32-bit number, most significant
byte first. The longest allowed is 16 MB. If a message changes so much that
earlier versions would not understand it, the number of the protocol grows too.
This is not necessary for something that can be missing, such as the `memory` of
a unit: whoever does not know it ignores it.

Files follow the `SendFiles` that asked for them, in the same order and without
anything in between. Their sizes are already known from the unit or from its
results.

## A receipt

A requester signs one for every unit that it accepts. Its text is JSON too:

    {"number": 54, "previous": "9c1e…", "requester": "ae58…", "worker": "17f2…",
     "credits": 6012.5, "is_total": false, "date": "2026-12-26"}

It is signed with the secret key of the requester, the one that proves its
identity. Text and signature are kept as they are, so anyone can check them.

Whoever signs a receipt admits a debt, so nobody gains anything by signing too
many. What others must notice is when one is hidden or changed. So the receipts
of a requester are numbered from 1, and `previous` is the hash of the text of
the one before, made with BLAKE3. If one is missing, there is a gap, and if one
has changed, the next one no longer fits. [receipt.rs](../src/receipt.rs) checks
this.

If a worker gives a wrong result, the requester no longer owes it anything. Then
it signs a receipt with negative `credits`, which take back what it still owed.

Friends read a receipt too, so it does not say what the work was about, nor at
what time of the day it was done.

**After a loss.** A node that comes back from a backup has lost its latest
receipts, but others may have read them. So it begins with a receipt for each
worker where `is_total` is true. It says how many credits the worker has ever
got, and not how many more. Its number is the time in seconds since 1970, which
is higher than any that was lost. Such a receipt does not have to fit after the
one before. But whoever reads it keeps the larger of two sums, the one that it
already knew and this one, so nobody can use it to hide a debt.

## What is checked

Nobody has to believe the other side:

- a received file must have the announced size and hash, or it is thrown away;
- a node can only ask for the files of the unit being discussed;
- the unit must need what was announced with `AskForTurn`, and no limit can be
  missing or larger than what the worker lends;
- a unit cannot bring libraries that were not announced, because the worker's
  owner decides which ones may come;
- the paths of inputs and results cannot lead out of their folder, must be
  written in their simplest form, and cannot be in each other's place;
- results must be of an accepted format, not larger than the job allows, and with
  names that every disk accepts;
- the states of a round must hold the same tensors, because they are averaged. A
  unit whose state does not fit is done again;
- `npy` files must hold numbers or text, and say so in the same words as numpy.
  Python objects can carry code, and Python has many ways to describe them;
- a worker cannot claim to have worked for longer than the requester waited, nor
  to be faster than any machine, nor that a unit held more memory than it could;
- the rounds that a worker has done by itself must follow the last one that the
  requester has, one after the other. All together cannot have taken longer than
  the time since it got the training. Each is checked like any other result;
- a worker keeps 50 trainings of the same requester at most, and shows each only to
  the one that has sent it;
- a receipt must be signed by the node that shows it, and fit after those that
  it has shown before, unless it is a total. Otherwise, neither what this node
  owes to others nor what they owe to it counts until its receipts make sense
  again, and `mulo credits` says why;
- the receipts of a node can name 1000 workers at most, and come 100 at a time;
- a node can only introduce itself, because the connection proves who it is. A
  name has 40 characters at most, and an introduction that makes no sense is
  ignored;
- a worker that stops a unit gets no other for a minute, whatever it says about
  itself, so one that stops them all cannot keep a job busy;
- whatever is shown to a person loses the characters that could take control of
  a terminal or turn a line around, and is cut if it is too long.

Nobody can keep the other side waiting forever either:

- the end of a unit, a turn, the last answer about a unit and new receipts may
  take long, but everything else must come within a minute;
- files must travel at 500 KB per second at least. Whoever has some of them from
  before must read them as fast, to see whether they are still whole;
- a unit waits for 45 seconds at most while another one receives files;
- a unit is stopped when it reaches its limits, even if the requester has
  stopped listening;
- nobody goes on with the training of a requester that does not come back for longer
  than the owner of the machine wants. After a month, its results go away.
