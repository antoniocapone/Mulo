# How to write a job

A job is a folder of scripts and a manifest: the file that tells Mulo what to
run, how to split it, and what it needs. The easiest way to begin is this:

    mulo new my-training

It makes a folder with a small training that works as it is, where you then put
your own network and data. In the page, the button New does the same. To see
more, the four jobs in [examples/unet](../examples/unet) also try several
settings and use what was trained, and [examples/yolo](../examples/yolo) uses a
library that the image does not have.

This page lists everything that a manifest can say.

Paths are relative to the folder of the manifest.

## What to run

```toml
[job]
name = "unet-train"
image = "torch"
code = "code"
run = ["python", "/job/train.py", "--steps", "100"]
libraries = ["timm==1.0.32", "einops"]
seed = 1

[inputs]
data = "data"

[work]
kind = "map"
units = 4
```

| Field | Meaning | If left out |
|---|---|---|
| `name` | How the job is called. Results go to `results/NAME`, next to the manifest, or to a folder with a number [if you send it again](#how-to-start-again). To choose another folder, send the job with `--results FOLDER` | |
| `image` | The Docker image to run in. Each owner decides which images may be used on their machine, so a job can only name one of those | |
| `code` | The folder with the scripts. Units find it in `/job` | |
| `run` | The command that every unit runs | |
| `libraries` | What the scripts import that is not in the image, as [explained below](#its-libraries) | nothing |
| `versions` | The exact version of some libraries, [also of those that the others need](#its-libraries) | the latest that fit |
| `seed` | A number that all units receive, for their random choices | `0` |
| `[inputs]` | Files or folders for the units, also [what another job makes](#what-other-jobs-have-made). Every unit gets all of them, or [a part](#its-data) | nothing |

**What a unit finds.** Its inputs in `/in`: the folder above appears as
`/in/data`. A single file also keeps its name, so `network = "yolo26n.pt"`
becomes `/in/network/yolo26n.pt`. The environment says which piece of the work
is its own: `MULO_UNIT` counts from 0 to `MULO_UNITS` - 1.
[work_unit.py](../examples/unet/code/work_unit.py) explains all variables. A
unit has no network, so whatever it needs must be in the image, in its libraries
or in its inputs.

**What a unit leaves.** The files it writes to `/out`. They must be data:
`safetensors`, `json`, `csv`, `npy` or `png`. If one is of another kind, the
whole unit fails when it ends, so use `/tmp` for what is not a result.

Formats that can carry programs, such as pickle, are refused. `torch.save`
writes pickle too, so save the weights of a network with
[`save_file`](https://huggingface.co/docs/safetensors/api/torch), as
[checkpoint.py](../examples/unet/code/checkpoint.py) does. An `npy` file can
hold an array of numbers or text, but no Python objects and no fields with
names.

**What a unit prints.** You can [watch
it](share.md#watch-what-your-scripts-print) while it runs. All that the job says
also goes to `results/NAME.log`, next to the folder with the results, and each
line there begins with the time. So the day after you can still read how a
training has gone. A script never has to wait for whoever reads. If it prints
faster than its lines can travel, some are left out, and a line says how many.

## Its data

Your node sends the inputs to every machine that works on the job. A machine
keeps the files that it has received, so each of them travels there only once,
however many units, rounds and jobs need it.

Every unit gets all the data, unless you say what to divide. This is how
[infer.toml](../examples/unet/infer.toml) gives each unit only some of the
pictures, which [another job has made](#what-other-jobs-have-made):

    [inputs]
    test = "draw.toml/unit-0/test"
    weights = "train.toml/best"

    [work]
    kind = "map"
    units = 4
    divide = ["test/*"]

The star means everything that is in `test`. Each file there goes to a single
unit, and so does each folder, with all that it holds. Every unit gets as many of
them, so it is best if they have about the same size. The weights go to all
units, because `divide` does not name them. The script simply works on what it
finds in `/in/test`, and does not have to ask which unit it is.

- **Files that belong together** go to the same unit if their names are the same
  up to the first dot. With `divide = ["photos/*", "labels/*"]`, whoever gets
  `photos/0001.jpg` also gets `labels/0001.txt`.
- **To divide what is further inside**, write a star for each level:
  `data/train/*/*` divides the photos in `data/train/cat` and `data/train/dog`,
  and everyone still gets `data/test`.
- **A single file cannot be divided.** Save your data in several, at least as
  many as there are units. [make_data.py](../examples/unet/code/make_data.py)
  makes 16 of them.
- **In a training**, a unit has the same part in every round, and if possible it
  goes back to the machine that already has that part.
- **Do not divide** what all units need. If you try several settings, for
  example, each of them needs all the data.

With a lot of data there are some limits to know:

- They must fit in the space that each owner gives to the files of jobs. There
  must be room for all of them on your machine, and on the others for what their
  units get. `mulo share --cache 100GB` makes more.
- A unit can get about a hundred thousand files, so pack small ones together.
- Whoever lends you a machine can read what it receives.

## What other jobs have made

An input can be what another job leaves. Write the name of that manifest, and
then what you want of its results. So `"train.toml/best"` is the folder `best`
that the last attempt at `train.toml` leaves.

If that attempt is still under way, the job waits until it is done. So you can
send a whole series of jobs in the evening, and find them done in the morning:

    mulo submit draw.toml train.toml infer.toml

If another machine does the first of them, it can [do them all](share.md#switch-your-machine-off)
while yours is switched off.

- **If you train again**, the jobs that you send after that use the new network.
- **To use an earlier attempt**, write where its results are, for example
  `"results/unet-train/best"`. A path like this one means what is there at this
  moment, so with it you can also try a network while its training goes on.
- **If you need all the results of a job**, write nothing after the slash, as in
  `"sweep.toml/"`.
- **If the job that others wait for fails**, or if you cancel it, they stop as
  well and say why. Resume them once it is done, or if what it has left is
  enough.

## Its libraries

`libraries` names what your scripts import and the image does not have. Write
the names as on [PyPI](https://pypi.org), with a version if you care which one.
Your node gets them, together with all that they need, and sends them along with
the scripts. The first time this takes some seconds: `transformers` comes to 200
MB. Later jobs find them ready.

Another machine can use them if both of these are true:

- **Its owner has allowed them**, with `mulo share --allow timm einops` or from
  the page. Those that they need come with them, and do not have to be allowed.
  An owner who has not decided yet sees that you would like to bring them. Once
  they agree, the job goes there within a minute.
- **Its image has the same Python** as yours. It does if both were built by the
  same version of Mulo.

What to do in some cases:

- **To use a network that others have trained**, give its files as an input.
  Units cannot download anything, so write `from_pretrained("/in/model")` and
  not `from_pretrained("gpt2")`.
- **To run a program that comes with a library**, start it with `python -m`.
- **To always have the same versions**, write them in `versions`, for example
  `versions = ["timm==1.0.32", "safetensors==0.8.0"]`. It can also name those
  that your libraries need, and nobody has to allow them for this. The job says
  which ones it has got, and [its recipe](#its-recipe) has them all.
- **To have a library in all your jobs**, add it to the image, on all machines.
  [The recipe of the image](../images/torch/Dockerfile) says how. This is also
  the only way for those that have code of their own for the GPU, such as
  `torch`, and for those that PyPI does not offer ready to use.

## Its settings

You probably want to try a training with more than one learning rate. Give a name to
what you may want to change, and write that name between curly brackets where the
command needs it:

    [job]
    run = ["python", "/job/train.py", "--learning-rate", "{learning_rate}"]

    [settings]
    learning_rate = 0.003

Now one command sends a training for each value, and each goes to the machine where
it ends first:

    mulo submit train.toml --try learning_rate=0.001,0.003,0.01

With the manifest instead of a number, `mulo metrics` shows all the jobs that you
have sent with it, from the best to the worst:

    $ mulo metrics train.toml
    learning_rate    loss  best round  job
            0.003  0.0412          31   13  done, on pc
            0.001  0.0518          39   12  done, on pc
             0.01  0.2201           4   14  done after 14 of 40 rounds, on laptop

- **Which one is the best** depends on the number that you name with
  [`best`](#its-best-round). Without it, they are in the order in which you sent them.
- **With more than one `--try`** there is a job for every combination, and at most 20 at
  a time.
- **`--set learning_rate=0.01`** changes a value for one job, without changing the file.
- **A job keeps its values.** `mulo resume` goes on with the same ones, and they are
  in [its recipe](#its-recipe).
- **A setting that the command does not use is a mistake**, because changing it would
  change nothing. Other words between brackets stay as they are.
- **If another job uses the results of `train.toml`**, it gets those of the attempt that
  you sent last, which need not be the best.

In the page, write the values with a comma between them before you send the job. Then
"Compare attempts" shows the same table.

To try values that take less than a few minutes each, use a job whose units are
independent, such as [sweep.toml](../examples/unet/sweep.toml).

## Its metrics

A script can say how good its result is, in a file called `metrics.json`:

    metrics = {"learning_rate": 0.01, "loss": 0.0595, "overlap": 0.913}
    Path("/out/metrics.json").write_text(json.dumps(metrics))

`mulo metrics`, followed by the number of the job, puts what all units say in
one table. In the page, the button Metrics shows the same table, which you can
sort. If the job has rounds, there is also a chart for each number that changes.

To see whether a change has helped, send the job again and compare the two, for
example with `mulo metrics 12 13`. Of a training this shows [the best
round](#its-best-round), or the last if the job does not look for the best. Then
it says what you have changed, as far as [their recipes](#its-recipe) tell:

    What changes from job 12 to job 13:
      seed: 2 instead of 1
      code/unet.py has changed

In the page, choose up to four other jobs next to "Compare with". Their lines then
appear in the same charts, each in a colour of its own.

- **The names are yours.** A value can be a number or a short text. Lists are
  left out.
- **If each unit tries other settings**, write them there too, as
  [train.py](../examples/unet/code/train.py) does with the learning rate.
- **Do not write how long it took**, because the same unit must always [give the
  same result](#how-to-know-that-results-are-right).

A job can do without metrics. Mulo only shows them to you, unless you ask it to
keep [the best round](#its-best-round) of a training.

## How to split it

Starting a container takes a second or two, so a unit should last at least half
a minute. It should not last for hours either: if its machine is switched off,
or its owner takes it back, it starts again elsewhere from its beginning.

**Independent units**, for inference or to try several settings, use
`kind = "map"` as above.

**Training** works in rounds. All units of a round start from the same state,
and Mulo averages the states they arrive at. The next round starts from there.

```toml
[job]
name = "unet-train"
image = "torch"
code = "code"
run = ["python", "/job/train.py", "--steps", "100"]

[work]
kind = "rounds"
rounds = 5
units = 1
state = "checkpoint.safetensors"
best = "highest overlap"

[limits]
gpu = "preferred"
cpus = 2
memory = "2GB"
timeout = "15m"
results = "1GB"

[verify]
replicate = 0.1
check = ["python", "/job/check.py"]
```

`state` is the file in `/out` that holds the state. From the second round on,
units find it in `/in/state`. It must be a `safetensors` file.

With one unit per round this is an ordinary training that saves a checkpoint
after every round. One machine at a time works on it: the one where it ends
first, or the one that [you choose](#where-it-runs).

With more units, several machines train together and learn from more data in the
same time. Your script has to take care of three things, as
[train.py](../examples/unet/code/train.py) does:

- **All units begin with the same network.** In the first round there is no
  state yet, so set the random seed to `MULO_SEED` before you make the network.
  The average of networks that began differently is useless.
- **Each unit learns from different data.** [Divide them](#its-data), or let the
  script pick them with a random generator that depends on `MULO_UNIT`.
- **All units save the same tensors**, with numbers of 32 or 64 bits. Mulo does
  not average weights of 16 bits, so save them with 32 even if you train with
  less. Whole numbers, such as a count of steps, are those of the first unit.

A round lasts as long as its slowest unit, so ask for as many units as you have
machines of similar speed. Then each of them gets one. A machine that would only
keep the others waiting, such as a laptop next to a GPU, gets nothing to do.

More machines do not mean more steps: the average only makes each step more
reliable, because more data went into it. That pays when one machine cannot see
all the data in the time you have. With little data, begin with one unit: when
we trained YOLO on 480 pictures, two machines arrived hardly further than one of
them alone in the same time.

You do not have to change the manifest to try both ways. This number of units
counts more than the one that is written there, also when the job goes on later:

    mulo submit train.toml --units 1
    mulo submit train.toml --units 3

To start from a state that you already have, give it as an input called
`state`, for example with `state = "train.toml/state"` under `[inputs]`.
The first round finds it in `/in/state`, as if another round had left it there.

## Its best round

A training leaves the state of its last round, in `results/NAME/state`. But the
last network is not always the best: one that learns for too long can get worse
on what it has never seen. So let your script measure it on such data, and write
the result to its [metrics](#its-metrics). Then say in the manifest, under
`[work]`, which of those numbers matters:

    best = "lowest loss"

Write `highest` for a number that should grow, as in `"highest accuracy"`. The
state of the best round so far is then kept too, in `results/NAME/best`.
`mulo jobs` and the page say which round it is.

- **The training goes on from its last round**, and never goes back to the best.
  To do that, give the best state to a new job, as an input called `state`.
- **With more units**, the average of their numbers counts. Each of them measures
  its own network, because Mulo averages the networks only later.
- **If you add `best` to a training that has already done some rounds**, only the
  last of those can still be the best. The states of the others are gone.

## When it ends early

A training that no longer gets better only keeps a machine busy. So next to
`best`, you can say how many rounds in a row may be no better than the best one:

    best = "lowest loss"
    patience = 10

After ten such rounds the training is done, even if it has more `rounds` to do.
It says so, and `mulo jobs` shows, for example, "done after 14 of 40 rounds".

- **To go on all the same**, run `mulo resume 12`, or choose "More rounds" in the
  page. The count then starts again, so it does at least ten more.
- **If the number is no longer a number**, such as a loss of `NaN`, the training
  fails at once, because no later round could recover from that. This round does
  not count, and the network of the one before is still there. Change something
  before you resume the job, or the same will happen again.
- **A round without the number** counts as one that is no better. So a script can
  also measure its network every few rounds, if `patience` is larger than that.

Without `patience`, a training always does all its rounds.

## Where it runs

The manifest does not say which machines do the work, because their names only
mean something on your network. You choose them when you send the job, with the
names that `mulo peers` shows:

    mulo submit train.toml --on pc --on tablet

Without `--on`, a job can go to all the machines that you trust, and to your
own. [Choose where a job goes](share.md#choose-where-a-job-goes) says how Mulo
decides, how to see it before, and how to move a job that is running.

With `--on`, nobody else works on the job, not even to repeat a unit. So if you
choose a single machine, nobody compares its results with those of another.
Only the job's own [check](#how-to-know-that-results-are-right) looks at them,
on your machine as always.

## How to go on with it

If the node stops, its jobs go on by themselves when it starts again, just as
they were sent. A job that failed, was cancelled or is done goes on when you say
so, with `mulo resume`. The manifest, the scripts and the inputs are then read
again, so you can change them first. What is done stays as it is:

- **A training** goes on from the end of its last round, and a larger number of
  `rounds` makes it longer. A round that was interrupted starts again from its
  beginning, so with short rounds there is less to lose.
- **Independent units** that are done are not repeated. So you cannot change how
  many there are, nor add files to those that they divide. To have a unit done
  again, delete its folder from the results.

The job goes on where it ran before. `mulo resume` can also choose other
machines, with `--on`, or let all of them take part, with `--anywhere`.

## How to start again

To try the same job with other settings, change them and send it again. It begins
from the beginning, and nothing of what you have is lost: every attempt has its
own folder, `results/NAME`, `results/NAME-2`, `results/NAME-3` and so on. You do
not have to wait until the one before is done. To know which attempt is better,
and what you had changed, compare [their metrics](#its-metrics).

The jobs that [use what this one leaves](#what-other-jobs-have-made) take it
from the last attempt, unless you write there which folder they should use.

## How to find it again

After a few weeks there are many jobs, and a number says little. Write down why you
have sent one, and give it labels that several jobs can share:

    mulo note 12 "a deeper network" --label "new data"

`mulo jobs new data` then shows only the jobs with all these words in their name,
manifest, [settings](#its-settings), note or state. In the page, use the button
Note, and the field above the list. Press a label to see all the jobs that have it.

Mulo remembers the last 50 jobs, and all those with a note, for as long as you
like.

## How to free space

Every attempt keeps its results, and networks are large. To see how much space each
job takes, run `mulo clean`, or press "Free space" in the page:

    $ mulo clean
      3  unet-train              1.2 GB  done
      4  unet-train              1.2 GB  done after 14 of 40 rounds

Nothing is deleted before you say which ones, as in `mulo clean 3 4 --yes`. This
cannot be undone.

- **These stay**: [the metrics](#its-metrics), so you can still compare the job with
  others, the log, [the recipe](#its-recipe), and whatever you have added to the
  folder. With the recipe you can make the same results again.
- **The job cannot go on any more**, because its last state is gone.
- **To keep the results of a job**, run `mulo note 12 --keep`. Those of a job that is
  running, or that another one needs, are never deleted either.
- **Of the jobs that Mulo no longer remembers**, you have to delete the folders
  yourself.

## Its recipe

You will go on changing your scripts, and months later you may wonder how you
got a certain network. So next to `results/NAME` there also is
`results/NAME.recipe`. It holds the scripts as the units have used them, and a
manifest, `job.toml`, that says everything else, also what yours had left out.
To do the same again, submit it:

    mulo submit results/unet-train.recipe/job.toml

The results go next to those of the first time. They are the same to the last
digit, if your script [allows it](#how-to-know-that-results-are-right) and they
come from the same kind of machine with the same image.

- **The data are not copied**, because they may be large. The recipe says where
  they were, and has a checksum for each input, under `[checksums]`. If one of
  them has changed since, the job says so.
- **To see how the scripts of two attempts differ**, line by line, compare the
  two folders, for example with `diff -r unet-train.recipe unet-train-2.recipe`.
- **If you resume a job with other scripts**, or change anything but the number
  of rounds, it leaves one more recipe, `results/NAME.recipe-2`. Its first lines
  say from which round on the job has used it.

## What it needs

`[limits]` says what one unit may use. A unit that takes more is stopped, and a
machine that lends less is left out. The values above are those used when
nothing is written.

| Field | Meaning |
|---|---|
| `gpu` | `"preferred"` uses the GPU of the machines that lend one. `"required"` leaves out all others. `"never"` always uses the processor |
| `cpus` | How many processors |
| `memory` | How much memory, such as `"512MB"` or `"4GB"` |
| `gpu_memory` | How much memory must be free on the GPU, such as `"8GB"`. Without it, nobody looks |
| `timeout` | How long it may take, such as `"90s"`, `"15m"` or `"2h"` |
| `results` | How much it may write to `/out` |

You do not have to guess these numbers for long. When a job is done, it says how
much of them it has needed:

    no unit took more than 41 seconds, of the 10m that it could, nor more than 412 MB of memory, of 2GB

Then you can ask for a bit more than that. The memory is measured once a second,
so a peak that lasts less may go unnoticed, and of a unit that is over in five
seconds nothing is said. The files that a unit reads and writes do not count,
because Linux only keeps them in memory while there is room.

With `gpu_memory`, a GPU that is too small counts as no GPU at all: with
`gpu = "preferred"` the unit uses the processor there, and with `"required"` that machine
is left out, as `mulo where` says. If a GPU is large enough but something else is using it,
such as a game, the job asks again every minute until there is room.

Two things to know about this number:

- **It is not a limit.** Nothing can keep a script from taking more of a GPU, and then
  the script fails by itself.
- **Leave some room.** A card of 16 GB has a bit less than that, and the screen uses some
  of it too. When a job is done, it also says how much of the GPU's memory was taken
  meanwhile. What other programs have taken in that time counts too, and PyTorch usually
  keeps more than it needs.

A machine lends itself for an hour per unit at most, until its owner chooses
another limit, for example with `mulo share --longest 6h`. This is true of your
own machine too. If the `timeout` of a job is longer, the job says so and waits.
Once a machine lends itself for that long, the job goes there within a minute.

Some limits are the same for every unit, whatever the manifest says:

- **Files** can be written only to `/out`, which takes 10,000 of them, and to
  `/tmp`, which takes 1 GB.
- **Memory** includes what is in `/tmp`, and what processes share among them,
  which is 1 GB at most. The workers of a PyTorch `DataLoader` share their
  batches in this way. If a unit says "unable to allocate shared memory" and
  then stands still, give it fewer workers or smaller batches.
- **Processes** can be 512, counting each of their threads as one.

## How to find its mistakes early

A job may have to wait for hours until it is its turn, only to stop at once because
of a typing mistake. So while it waits, your own machine tries it for a minute at
most, in the same closed container and with the same limits. It throws away what
the script writes, and sends nothing to anyone. If the script goes wrong, the job
ends there and says why. If not, the job keeps its place.

- **It only tries what it can run.** A job that says `gpu = "required"` is not tried on
  a machine without a GPU, and nothing is tried on a laptop that runs on its battery.
- **Too little memory is no mistake**, because another machine may have more. The same
  goes for the time.
- **If the script only goes wrong on your machine**, let the job go on with `mulo
  resume`. The same scripts with the same data are not tried again.

A mistake that shows up after the first minute still has to wait for its turn.

## How to know that results are right

Mulo gives some units to a second machine, without telling anyone, and compares
the results. It does so more often with a machine it does not know well. When
two results differ, a third run decides. Whoever was wrong gets nothing more
from the job, and loses its credit. This needs no configuration, but it works
only if **the same unit always gives the same result**:

- give every random choice a seed that depends on `MULO_SEED`;
- with PyTorch, call `torch.use_deterministic_algorithms(True)`;
- do not write times or dates to the results.

By default only machines of the same kind are compared, for example two with the
same GPU, because others round numbers differently. `[verify]` can do more:

| Field | Meaning | If left out |
|---|---|---|
| `replicate` | The share of units to repeat even when a machine is well known, from 0 to 1 | `0` |
| `tolerance` | How far apart the results of different kinds of machine may be. `0.05` is 5%. Only for `kind = "map"` | they are not compared |
| `check` | A command that decides whether a result is acceptable | nothing is checked |

**Inference** should set a `tolerance`. Numbers are compared by size, also those
inside `json` and `csv` files, and pictures by colour. But do not set it if a
tiny difference can change the result a lot. A detector, for example, leaves out
what it is not sure enough of: what one machine barely finds may be missing on
another, and an honest owner would pass for a cheat.

**Training** should have a `check`. Rounding differences grow at every step, so
two honest machines of different kinds arrive at different weights, and no
tolerance can help. The check runs on your own machine for every result that
comes from another. It finds the result in `/in/result`, next to everything the
unit received, and refuses it by failing.
[check.py](../examples/unet/code/check.py) measures whether the network still
works on pictures it has never seen. A check like this stops results that do
harm, but it cannot notice that someone skipped a few steps.
