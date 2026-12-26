# What nodes say to each other

## Before the first word

Nodes connect with QUIC, through the `iroh` library. A node is known by its
public key, and the connection proves that whoever answers has the secret key
that goes with it. All traffic is encrypted.

Both must speak the same version of the protocol, which is now `mulo/2`. If they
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

It says what the node is called, and for how long its machine is still lent:

    {"name": "office pc", "lent_for": "10m"}

`lent_for` is `null` if no end is in sight, and `"0s"` if the machine is not
lent now. It is not a time of the day, because the clocks of two machines may
disagree. The code is in [introductions.rs](../src/net/introductions.rs).

## A whole conversation

A conversation is about one work unit. The requester opens it, and it ends when
either side closes it. The code is in [protocol.rs](../src/net/protocol.rs).

    requester                                 worker

    AskForTurn {what the unit needs}  ─────>  waits in the queue
                                <───────────  YourTurn {device, kind, speed}
    Run {the unit and its files}  ─────────>
                                <───────────  SendFiles [the ones it is missing]
    the files, one after the other  ───────>
                                <───────────  Started
                                              starts the container
                                <───────────  Output "a line it printed"
                                <───────────  Output "another line"
                                <───────────  Ended {results, seconds}
    SendFiles [the ones it is missing]  ───>
                                <───────────  the files, one after the other
    checks the results
    Receipt {text, signature}  ────────────>
    closes

What a unit needs is an image, the names of the libraries that it brings and the
Python that they are for, room for its files, and its limits.

Units that start together mostly need the same files. So a worker receives files
for one unit at a time, and then the others are missing little or nothing.

The receipt may take a while, if the requester asks another machine to repeat
the unit. In the meantime the worker is already serving others.

Other endings are possible:

- the worker cannot help: it answers `Refuse {reason}`, and the requester asks
  again after a minute;
- the requester no longer needs the turn: it closes without `Run`;
- the owner of the worker takes the machine back: the worker stops the unit and
  says `TakenBack`. There is nothing to send or to pay, and nobody has done
  anything wrong;
- the unit fails: the worker says `Ended {reason}`, and there is nothing to send
  or to pay;
- the results are wrong: the requester says `Refuse {reason}` instead of sending
  a receipt.

Either side can also leave at any moment. The other one notices and cleans up:
a worker stops the container, a requester gives the unit to someone else. A node
that is stopped says goodbye by closing its connections, so nobody takes it for
one that has failed.

## How it is written

A message is JSON, preceded by its length as a 32-bit number, most significant
byte first. The longest allowed is 16 MB. If a message changes so much that
earlier versions would not understand it, the number of the protocol grows too.

Files follow the `SendFiles` that asked for them, in the same order and without
anything in between. Their sizes are already known from the unit or from its
results.

## A receipt

The text of a receipt is JSON too:

    {"requester": "ae58…", "worker": "17f2…", "job": "unet-train-5d1c9a02",
     "round": 3, "unit": 0, "credits": 6012.5, "date": "2026-12-24T21:15:08+00:00"}

It is signed with the secret key of the requester, the one that proves its
identity. Text and signature are kept as they are, so anyone can check them
later.

## What is checked

Nobody has to believe the other side:

- a received file must have the announced size and hash, or it is thrown away;
- a node can only ask for the files of the unit being discussed;
- the unit must need what was announced with `AskForTurn`, and no limit can be
  missing or larger than what the worker lends;
- a unit cannot bring libraries that were not announced, because the worker's
  owner decides which ones may come;
- the paths of inputs and results cannot lead out of their folder;
- results must be of an accepted format, and not larger than the job allows;
- `npy` files must not contain Python objects, which can carry code;
- a worker cannot claim to have worked for longer than the requester waited, nor
  to be faster than any machine;
- a receipt must be signed by the requester, and be about the unit just done;
- a node can only introduce itself, because the connection proves who it is. A
  name has 40 characters at most, and an introduction that makes no sense is
  ignored;
- a worker that stops a unit gets no other for a minute, whatever it says about
  itself, so one that stops them all cannot keep a job busy;
- whatever is shown to a person has its control characters removed.

Nobody can keep the other side waiting forever either:

- the end of a unit, a turn and a receipt may take long, but everything else
  must come within a minute;
- files must travel at 500 KB per second at least;
- a unit waits for 45 seconds at most while another one receives files;
- a unit is stopped when it reaches its limits, even if the requester has
  stopped listening.
