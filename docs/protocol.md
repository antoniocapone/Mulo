# What nodes say to each other

A conversation is about one work unit. The requester opens it, and it ends when
either side closes it. The code is in [protocol.rs](../src/net/protocol.rs).

## A whole conversation

    requester                                 worker

    AskForTurn {image, limits}  ───────────>  waits in the queue
                                <───────────  YourTurn {device, kind, speed}
    Run {the unit and its files}  ─────────>
                                <───────────  SendFiles [the ones it is missing]
    the files, one after the other  ───────>
                                              starts the container
                                <───────────  Output "a line it printed"
                                <───────────  Output "another line"
                                <───────────  Ended {results, seconds}
    SendFiles [the ones it is missing]  ───>
                                <───────────  the files, one after the other
    closes

Two shorter endings are possible:

- the worker cannot help, now or later: it answers `Refuse {reason}`;
- the requester no longer needs the turn: it closes without `Run`.

Either side can also leave at any moment. The other one notices and cleans up:
a worker stops the container, a requester gives the unit to someone else.

## How it is written

A message is JSON, preceded by its length as a 32-bit number, most significant
byte first. The longest allowed is 16 MB.

Files follow the `SendFiles` that asked for them, in the same order and without
anything in between. Their sizes are already known from the unit or from its
results.

## What is checked

Nobody has to believe the other side:

- a received file must have the announced size and hash, or it is thrown away;
- a node can only ask for the files of the unit being discussed;
- the unit must have the image and the limits announced with `AskForTurn`;
- the paths of inputs and results cannot lead out of their folder;
- results must be of an accepted format, and not larger than the job allows;
- whatever is shown to a person has its control characters removed.
