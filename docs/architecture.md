# How the code works

This page follows one job through the code, from the command that sends it to
its results. Read it with the source next to you: every step names the file to
open, and [lib.rs](../src/lib.rs) lists them all, grouped by what they are for.
[The idea](ideas.md) and the pages after it explain what the code is for, and
[Decisions](decisions.md) why it is done this way.

## The words

| Word | Meaning |
|---|---|
| node | The program running on one machine, started with `mulo start` |
| requester | A node that sends a job |
| worker | A node that lends its machine. Every node is both |
| job | What a manifest such as `examples/unet/train.toml` describes |
| work unit | A piece of a job: one run of its program, in one container |
| round | A set of units that start from the same state |
| whole job | One whose rounds have a single unit, so that one machine at a time does it. Any other job is split |
| state | What one round leaves to the next, such as a network's weights |
| recipe | What a job was made from: its scripts, and a manifest that sends them again |
| screen | What a script shows while it runs, as a terminal would |
| errand | A training that a requester has left on a worker, which can begin or go on with it alone |
| keeper | The worker that has such an errand of ours |
| offer | What a worker says that it could do for a unit, without promising it |
| turn | Permission to run one unit on a worker |
| credit | The work of a billion multiplications |
| receipt | A signed text in which a requester says how much it owes a worker for some work |
| peer | Another node nearby |
| friend | A peer whose owner and ours trust each other. No other is ever used |

## Following a job

    mulo submit examples/unet/train.toml

**1. The command meets the node.** [main.rs](../src/main.rs) reads the command
and passes it on, because the work is done by the node that is already running.
They talk through a socket file, see [control.rs](../src/control.rs), and
[commands.rs](../src/commands.rs) lists all that the node can be asked, and
[naming.rs](../src/naming.rs) finds the machines that our owner names, for
example with `--on`. The page in the browser asks for the same things, as
explained [below](#the-page).

From here on the job belongs to the node: [jobs.rs](../src/jobs.rs) gives it a
new folder for its results, and keeps it going even if you close the terminal, or
if the node stops and [starts again](#going-on-after-a-stop). The job writes how
it is going in a report, [progress.rs](../src/progress.rs), and the terminal reads
it there. The report only has the last lines, but [log.rs](../src/log.rs) writes
all of them to a file next to the results.

**2. The manifest becomes files.** Whoever has none begins with a copy of
[examples/new](../examples/new), which [new_job.rs](../src/new_job.rs) makes.
[job.rs](../src/job.rs) reads the manifest and lists the job's scripts and
inputs. If our owner wants its rounds split into another number of units, that
number takes the place of the one in the manifest here, so nobody else has to know
about it. Some inputs may be what another job makes: [inputs.rs](../src/inputs.rs)
finds out which job that is, and waits until it is done.

All these files are copied to the store, [store.rs](../src/store.rs), which
names each of them after its content. From here on a file is known by its hash,
and nobody ever needs the same one twice. If the scripts need libraries that are
not in the image, the node gets them now, as explained [below](#libraries).

Then [recipe.rs](../src/recipe.rs) leaves the recipe of the job next to its
results, before its first unit starts. It can also tell what differs between the
recipes of two jobs, for whoever compares them.

**3. The job becomes units, and the scheduler runs them.**
[submit.rs](../src/submit.rs) begins the job, and
[training.rs](../src/training.rs) goes through its rounds, one after the other. If it has
none, [mapping.rs](../src/mapping.rs) has its units done.
[units.rs](../src/units.rs) splits a round into its units, and divides the data
among them if the manifest says so. `run_round` in
[scheduler.rs](../src/scheduler.rs) is the heart of the program: it hands out
the units of a round and collects what comes back. [team.rs](../src/team.rs)
knows the workers: it asks them for turns, and leaves out those that cannot
help, or that our owner has not chosen for this job. [tally.rs](../src/tally.rs)
counts what each of them has done, for the price and the payment.
[round.rs](../src/round.rs) knows the units: which ones are done, running or
still to do. The next one goes to the worker that would be the first to finish
it. Whoever has one already counts as slower, so machines that are almost as
fast get one each. A worker gets again the units that it had in earlier rounds,
if possible, because it already has their files. From how long the units and
rounds so far have taken, [forecast.rs](../src/forecast.rs) works out when the
job is going to end.

If a round has a single unit, only one machine at a time can work on the job. How
Mulo chooses it is explained [below](#where-a-whole-job-goes).

**4. Requester and worker talk.** There is one conversation for each unit.
[requester.rs](../src/requester.rs) is our side, [worker.rs](../src/worker.rs)
is the other, and [protocol.rs](../src/net/protocol.rs) holds what they can
say. [protocol.md](protocol.md) shows a whole conversation. What we hear about a
unit goes to its [reporter.rs](../src/reporter.rs), which tells our owner.

`talk_to` in [node.rs](../src/node.rs) opens the conversation. The machine that
sent the job is a worker too, and is spoken to in the same way, only through
memory instead of the network.

**5. The worker's queue gives turns.** [queue.rs](../src/queue.rs) knows how
much of the machine its owner lends ([settings.rs](../src/settings.rs)) and how
much is in use. A requester waits there until it is its turn. If several are
waiting, their credit decides who is next, as explained below. Others get turns
only while the machine is lent, and stop when its owner
[takes it back](#taking-a-machine-back). If a job says how much memory of the GPU it needs,
[gpu_memory.rs](../src/gpu_memory.rs) looks whether it is free as soon as the turn has
come, and later how much of it was taken.

**6. The unit runs.** [runner/mod.rs](../src/runner/mod.rs) says what this
means, and [docker.rs](../src/runner/docker.rs) does it. It starts a container
that sees nothing but its inputs, follows [what it prints](#watching-a-script)
and how much memory it holds, and stops it if it breaks a limit.
[unpack.rs](../src/runner/unpack.rs) brings what it leaves in `/out` to the
store, and [results.rs](../src/results.rs) only lets plain data pass.

**7. The results come back, are checked, and are paid.** The requester fetches
the files it does not have. How it knows that they are right, and what the worker
gets for them, is explained [below](#checking-the-others).

**8. The results are saved.** As soon as nobody is going to question a result
any more, `settle` in `scheduler.rs` saves it in the job's folder, with the help
of [saving.rs](../src/saving.rs). So a job that is cancelled, or that fails,
keeps what was ready. If the units say how good their results are,
[metrics.rs](../src/metrics.rs) puts it all in one table for our owner.
[ranking.rs](../src/ranking.rs) compares all jobs of a manifest, whose settings
[job_settings.rs](../src/job_settings.rs) puts in the command of their units.

**9. The round ends.** Back in `training.rs`, [reduce.rs](../src/reduce.rs)
averages the states of all units into the one that the next round starts from.
This needs states with the same tensors, so `look_for_misfits` in `scheduler.rs`
has already let others do the units whose state did not fit. The average is
saved too, and the [diary](../src/diary.rs) writes down that the round is over.
If the manifest says what makes a round good, [best.rs](../src/best.rs) compares
it with the best one so far, and keeps a copy of its state if it is better. It
also ends the training if too many rounds in a row were not.

**10. The owner hears how it ended.** `carry_through` in `jobs.rs` passes on
every job that ends to whoever wants to know.
[notifications.rs](../src/notifications.rs) does, and shows a notification on
the desktop, unless the job was sent so recently that its owner must still be
looking. In the tests nobody wants to know, so nothing appears on the screen of
whoever runs them. [own_command.rs](../src/own_command.rs) runs the command that the
owner has [chosen for this](notify.md), also for a training that this machine has
done while its requester was away.

## Where a whole job goes

The units of a split job go to whoever is free. A whole job, like any common
training, has nothing to give to a second machine, so it should be on the right
one. And if there are several such jobs, they should not get in each other's way.

**Asking.** When the job begins, `ask_for_offers` in `team.rs` asks each worker
what it could do, and [offers.rs](../src/offers.rs) has both sides of this
question. The worker says how fast it is, and in which part of its time it would
work for us: `share_for` in `queue.rs` works this out from who else is there, and
from the credit of each.

**Deciding.** [dispatcher.rs](../src/dispatcher.rs) knows all the whole jobs of our
owner. Every time that something changes, it makes one `Plan` for all of them:

1. Whatever has begun keeps its machine.
2. Between two rounds a job may move, but only if the rest takes less than half the
   time elsewhere.
3. The others follow in the order in which they were sent. Each goes where it ends
   first, after those that are already there. Two run together only if there is room
   for both, and never on the same GPU. As they [slow each other
   down](measurements.md#several-trainings-at-once), a free machine is often better.

If our owner has put some jobs first, as [precedence.rs](../src/precedence.rs)
explains, the plan does this for them alone, and only then for the others. Of those
others it keeps only the rounds that are running, because nobody interrupts them.

How long a job takes follows from how much work it is, from the speed of the machine
and our part of its time, and from the files that have to travel, if anyone has ever
measured the line. [experience.rs](../src/experience.rs) knows how much work it is:
first from the last time that the same manifest was sent, and then from the rounds
that are done. As long as nobody knows, a job counts as much as the others.

**Going there.** In every round `find_a_place` in `scheduler.rs` tells the
dispatcher how the job is doing, and reads where it goes. It asks only that machine
for a turn, once no other job comes first. If the machine leaves, the job goes on
elsewhere from its last whole round. If a round goes wrong there, another machine
tries, as long as one is free.

A machine that has a whole job to do gives no second opinions, unless we have to find
out who is wrong.

**Showing it before.** Our owner may want to know all this before sending a job, with
`mulo where` or in the page. [candidates.rs](../src/candidates.rs) then asks the
machines the same question as a job that begins, and gives their answers to the same
dispatcher. So what it shows is what would happen.

**Moving it.** With `mulo move`, our owner chooses other machines for a job that goes
on. [moving.rs](../src/moving.rs) first makes sure that it would not have to wait
there, because then the round that is running would be lost for nothing. Then the job
hears about the choice: `scheduler.rs` gives to others what runs on the machines that
are left out, and all the rest stays as it is.

## Going on without the requester

A whole job goes on even if whoever sent it is switched off. As long as the
requester is there, it decides about every round, as above. The rest only begins when
the two lose sight of each other.

**On the worker's side:**

1. With each round come the instructions for those that follow. `begin` in
   [errands.rs](../src/errands.rs) keeps them as an errand. A job that waits for its turn
   comes before its first round, through `receive` in
   [entrusting.rs](../src/entrusting.rs). If a job has no rounds, its units take their
   place here, one after the other.
2. The unit runs in [running.rs](../src/running.rs), apart from the conversation about
   it. So `worker.rs` can lose the conversation without stopping the unit. It stops it if
   the requester closes the conversation, because then it no longer wants the unit.
3. `look_after` waits for the end of the round. If the requester is out of reach, it
   gets the next one ready, waits for a turn in the queue like anyone else, and runs it.
   If the same requester has left several trainings, `may_ask_for_a_turn` keeps them in its
   order. The queue cannot do this. After every round a training goes to its end again, so
   two of them would take turns.
   It ends the training in the same cases as the requester would, with the same code in
   `best.rs`. It also ends when our owner no longer wants to work for someone who is away.
   An errand may need what another one leaves. Then `take_from_others` waits until that
   one has gone well, and [awaited.rs](../src/awaited.rs) finds the files.
4. After each of these rounds, [notebook.rs](../src/notebook.rs) writes down how far the
   training has got, once its files are safe on the disk. When the node starts again,
   `go_on` waits a moment for the requester, and then carries on from there.

**On our side:**

1. If the dispatcher has given a training a place where it has to wait, `scheduler.rs`
   leaves it there with [entrusting.rs](../src/entrusting.rs). If it begins elsewhere in
   the end, nothing is lost but the time that its files have travelled.
   Meanwhile [rehearsal.rs](../src/rehearsal.rs) tries it on our own machine, to find out
   whether its script has a mistake. It does this for any job that has to wait.
   A job that still waits for the results of others is not that far yet, and has no files
   from them. If a single machine keeps those others, [chains.rs](../src/chains.rs) leaves
   it there too, and says which inputs come from which errand.
2. [keepers.rs](../src/keepers.rs) knows which worker has the errand for a job, and when
   we last knew all that it had done. The diary knows the first of the two as well, so a
   node that starts again asks the right one.
3. If we have lost sight of the keeper since then, [catching_up.rs](../src/catching_up.rs)
   comes before the next round is given to anyone. It waits for the keeper.
   [presence.rs](../src/net/presence.rs) works out whether it was the keeper that left or
   us, from whether this computer has slept and still has its place in the network. Only
   if it was the keeper, others go on after a minute.
4. [collecting.rs](../src/collecting.rs) follows the round that is running there, and
   brings the results of the others. `take` in `training.rs` checks them, writes them in
   the diary all at once, and pays for them. Only then the worker forgets them. For a job
   without rounds, `take` in [mapping.rs](../src/mapping.rs) does the same. If the job was
   left there by `chains.rs`, it only counts if it has begun with the files that we would
   use now.

The two may disagree about what is still to do, for example because we have cancelled the
job while the worker was away. So whenever they meet,
[unwanted.rs](../src/net/unwanted.rs) tells it which ones we still want, and in which
order. [leaving.rs](../src/leaving.rs) tells our owner which jobs would go on without this
machine.

## Watching a script

What a script prints takes this way from its container to whoever is looking:

1. `docker.rs` listens to the container from before it starts, and hears every piece
   as soon as it is written. If nobody took them the script would have to wait, so
   this never waits for a reader.
2. [pen.rs](../src/pen.rs) understands them as a terminal does. It knows how a
   progress bar goes back and writes its line again.
3. [screen.rs](../src/screen.rs) keeps the last lines, and those that the script can
   still change. Whoever reads does so at their own pace, and gets to know how many
   lines they have missed.
4. `worker.rs` reads the screen of its unit, and tells the requester what is new.
5. `reporter.rs` writes the lines that have ended in the log of the job, and shows
   everything in its [terminal](../src/terminal.rs). There is a screen for each unit
   that runs at the same time as others, and the next unit goes on below.
6. [watching.rs](../src/watching.rs) passes a screen on to `mulo watch`, which draws it
   with [drawing.rs](../src/drawing.rs). The page asks for it twice a second, in
   [terminal.js](../page/terminal.js).

All this comes from someone else's program, so [text.rs](../src/text.rs) takes
away whatever could do harm. The worker does this to what the script prints, and
the requester once more to what the worker sends. Only colours are left, which
[colours.js](../page/colours.js) shows in the page.

## Checking the others

A worker could return anything, by mistake or to save effort. Our own machine
is the only one we take at its word. [Checking results](checking.md) explains the
idea, and this is where it is in the code.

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

If our owner has chosen a single machine for the job, nobody else may run its
units, so there are no second opinions.

Only machines of the same kind are compared, unless the job has a tolerance. The
ledger remembers how many results of each node were confirmed since its last
wrong one.

**The job's own check.** The author of a job can also write a program that looks
at every result. `find_fault` in `verify.rs` runs it as one more unit, on our
own machine.

What this cannot do: two workers that agree to lie in the same way are believed,
and what a liar did in the earlier rounds of a training stays there.

## Keeping credit

Every node keeps an account with each of the others, in its own
[ledger](../src/ledger/mod.rs). Nobody else can write there, so nobody can give
itself credit. [Merit](merit.md) explains the rules, with an example.

**Earning.** Once nobody is going to repeat a unit any more, `pay` in
`scheduler.rs` adds its price to what we owe the worker, and signs a receipt for
it. [price.rs](../src/price.rs) finds the price: all units of a job are worth
the same, so a slow machine does not earn more than a fast one. Work is speed
multiplied by time, and every node measures its own speed with a small training,
[speed_test.py](../src/runner/speed_test.py).

**Spending.** When that worker sends us a job of its own, it waits in our queue
like anyone else, but it gets more turns than those to whom we owe less.
[merit.rs](../src/merit.rs) works out the order. Our own jobs always come first.

**Paying back.** The queue also measures how much each requester uses the
machine, for as long as a turn lasts and whatever comes out of it. What we owe
is the difference:

| In our ledger | What it says | Who measured it |
|---|---|---|
| `received` | Work that the other node did for us | We did, when we accepted it |
| `given` | Work that we did for the other node | Our own queue |
| `work` | Work that others did for that node | That node, in its receipts |

A node that gives a wrong result loses all that we owe it, and all that others
owe it because of us.

**Working for our friends.** Say that we owe something to the laptop, and the
laptop to the pc. Then the pc can use some of the credit that the laptop has
with us. [debts.rs](../src/debts.rs) works out how much, and `queue.rs` gives
turns accordingly. The credit of a friend is the most that it can give away, so
inventing debts gains little, and inventing nodes gains nothing.

To know about these debts, nodes show each other their receipts, in
[net/receipts.rs](../src/net/receipts.rs). Each receipt names the one before, so
[receipt.rs](../src/receipt.rs) notices if one is missing or has changed. What
was read is added up in [ledger/receipts.rs](../src/ledger/receipts.rs). In what
a node did for us, only our own accounts count: a requester that signs for less
than it got would otherwise keep its credit forever.

**Coming back.** `mulo backup` saves the key, the settings and the ledger of a
node, and `mulo restore` brings them back, both in
[backup.rs](../src/backup.rs). After that the node knows less than its friends
have read in its receipts, which would look like cheating. So `sign_totals` in
`ledger/receipts.rs` signs for all that it owes, as
[protocol.md](protocol.md#a-receipt) explains.

With a single wrong bit in its key, a node would come back as another one, and
its credit would be lost. So a backup begins with the checksums of all that is
inside, and the ledger says whose it is.

What this cannot do: workers say by themselves how fast they are. An
exaggeration only fails if our own machine runs some units of the same job,
because then nothing but our own measures counts.

## Libraries

A unit has no network, so it cannot get the libraries that its image lacks. The
node that sends the job gets them for everyone, and sends them along like the
scripts. [libraries.rs](../src/libraries.rs) has what a job says about them.

**Getting them.** `get_libraries` in `submit.rs` asks the runner, and
[pip.rs](../src/runner/pip.rs) runs pip in the job's image. This container is
locked down like that of a unit, but it is the only one that reaches the
network. So nothing runs there except pip, which only takes packages that are
ready to use: to prepare the others it would run code that comes with them.
[shelf.rs](../src/runner/shelf.rs) remembers what came out, for the next job
that wants the same.

**Using them.** A unit finds them in `/libraries`, in a folder named after the
Python that they were made for. The node tells the Python of the image to look
in the folder with its own name, which [image.rs](../src/runner/image.rs) has
found out. A machine whose image has another Python refuses the unit.

**Getting the same ones again.** A manifest can name exact `versions`, which pip
takes as a list of constraints: it follows them for what it needs, and gets
nothing else because of them. Recipes have the versions of all that a job has
brought.

**Allowing them.** With its first message a requester says what a unit `Needs`,
which includes the names of the libraries in the manifest. The worker's queue
refuses those that its owner has not allowed. [asking.rs](../src/asking.rs)
remembers for a day who wanted them, so that `mulo share` and the page can ask
the owner.

This lets owners decide what their machine is used for, but it is not what keeps
it safe: a job could copy a library among its scripts, and nobody would notice.
What keeps the machine safe is the closed container.

## The image

Units run in an image with Python and PyTorch. Its recipe,
[images/torch/Dockerfile](../images/torch/Dockerfile), is also inside the
program, so whoever has the program needs nothing else.
[prepare.rs](../src/prepare.rs) gives it to Docker, and says which PyTorch suits
this machine: the one for processors, or one for its GPU and its driver.

This downloads much and takes minutes, so it only happens when the owner runs
`mulo prepare`, or `mulo install` where there is no image yet. A node never does
it by itself: if it finds no image, it stops and says what to run.

## Finding the other machines

[discovery.rs](../src/net/discovery.rs) announces this node on the local
network and listens for others. It starts again when the network changes, as
happens to laptops. What it hears proves nothing, so it is only used to know
where to call.

[net/mod.rs](../src/net/mod.rs) keeps a connection open with every node that our
owner trusts, as recorded in the [ledger](../src/ledger/mod.rs). The connection
proves who is on the other side. `serve` then waits for the other node to start
conversations. Those about a unit go to `worker.rs`, the one about our receipts to
`net/receipts.rs`, and the short questions to the files that have their answers.

The two nodes also introduce themselves to each other, and again whenever
something changes: what they are called, and for how long their machine is still
lent. This is in [introductions.rs](../src/net/introductions.rs). The ledger
remembers the names, so a machine has one even while it is away. The names that
discovery hears are only used for nodes that we do not trust, because there
anyone could give another name to a machine of ours.

[speed.rs](../src/net/speed.rs) measures how fast files travel between the two.
It counts the bytes of the files that jobs need anyway, except the first ones:
they seem to leave at once, but only fill the buffers along the way. If our owner
wants to know before anything travels, [line.rs](../src/net/line.rs) tests the
line, with rules that keep it from being a nuisance. The ledger remembers what
was measured last, whichever way.

[statistics.rs](../src/statistics.rs) asks the other machines what they are and
how busy they are, but only while our owner is looking at them. When others ask,
[load.rs](../src/load.rs) measures this machine. It keeps the answer for two
seconds, because several of them may ask at once. What our owner hides is taken
out before anything is sent, so nobody has to be trusted not to look.

A node that we do not trust is turned away, but
[asking.rs](../src/asking.rs) remembers it for a while. If it called, its
owner trusts us already, so all that is missing is a decision of ours. The page
asks for it.

## Taking a machine back

An owner lends a machine at certain hours or always, and can take it back
earlier, for example with `mulo share --stop-in 10m`. A laptop also stops being
lent two minutes after it was unplugged, unless its owner lends it on its battery
too. [power.rs](../src/power.rs) looks every five seconds at what Linux says of
the battery, and tells the queue. From all this,
[availability.rs](../src/availability.rs) works out whether the machine is lent
now, and until when.

**The others know it in advance**, because a node says it when it introduces
itself. `team.rs` then gives a worker only what should end in time. It knows how
long such a unit takes there, either from the last one or from the speed of the
machine, and adds a quarter to be safe. As long as nobody knows how long a unit
takes, it is worth trying.

**When the time comes**, `wait_until_taken_back_from` in `queue.rs` wakes up
whoever is serving others. `worker.rs` drops their units, which also removes the
containers, and answers `TakenBack`. The units of our owner go on. A node that
is stopped does the same: `close` in `node.rs` first takes the machine back, and
says goodbye at the end.

**The requester sees no failure.** The unit goes back to the ones still to do,
and neither side writes anything in its ledger. The worker gets nothing more for
a minute, because one that stops every unit would otherwise keep the job busy
forever.

## Staying awake

A computer that falls asleep leaves its work halfway. While there is some, and
the computer is plugged in, [awake.rs](../src/awake.rs) prevents it. It looks
once a second at whether a job of our owner would stop without this machine, and
whether the queue is serving others. `leaving.rs` knows which jobs would not.

Only the desktop and systemd can keep a computer awake, and each has a program
to ask them. The node runs those that it needs:

| What puts the computer to sleep | Who prevents it | For whose jobs |
|---|---|---|
| Nobody touches it | `gnome-session-inhibit` or `kde-inhibit`, whichever the desktop understands | Everybody's |
| The same, on any other desktop | `systemd-inhibit`, which also keeps the screen on | Only our owner's |
| The lid is closed | `systemd-inhibit` | Only our owner's |
| Our owner chooses to suspend it | Nobody | |

**Nothing stays behind.** Each of these programs lasts as long as a command that
it runs. Ours reads from a pipe that only the node holds open. When the node
closes it, or ends for whatever reason, the command ends too, and the computer
may sleep again.

**The screen locks all the same.** Desktops lock it just before the computer
goes to sleep. If the lid is closed and the computer stays awake, `lock_screen`
asks for it.

**Waking others.** If an owner allows it, a node says how to wake its machine
when it introduces itself, and the others keep this in their ledger. `team.rs`
knows which machines were asleep when a job began, and `wake_others` wakes them
if the job takes long enough, or if nobody else can do it. The message that does
it is in [waking.rs](../src/net/waking.rs). It only goes to networks that begin
at a real network card, and not, for example, into a VPN.

## The page

`mulo open` shows the node in a browser. The page decides nothing by itself. It
draws how the node is, and gives it the same commands as the terminal.

**On the node's side**, [page/mod.rs](../src/page/mod.rs) answers the browser.
[status.rs](../src/status.rs) describes the whole node in one go, and
[chooser.rs](../src/page/chooser.rs) helps to find a manifest on the disk. The
files of the page are in the folder [page](../page), and become part of the
program when it is built.

**On the browser's side** there are plain JavaScript modules, without libraries
and with nothing to build. [app.js](../page/app.js) asks for the status once a
second and passes it on to `name.js`, `lend.js`, `machines.js`, `wishes.js`,
`send.js`, `jobs.js`, `terminal.js` and `credits.js`. Each of them builds its
part of the page from the status, as if it were the first time.
[draw.js](../page/draw.js) then changes only what differs from what is on the
screen.

Some of what the page shows takes longer to find out, so it asks for it only while
our owner is looking. In the cards from which they choose where a job goes, in
[where.js](../page/where.js), `candidates.rs` says what each machine could do, and
[statistics.js](../page/statistics.js) how busy it is. If our owner wants to see
the metrics of a job, alone or next to those of a few others,
[metrics.js](../page/metrics.js) asks for them too, and for what differs between
their recipes. [chart.js](../page/chart.js) draws the metrics that change, and
[ranking.js](../page/ranking.js) shows all attempts at a job.
[archive.js](../page/archive.js) has the search, the notes and the way to free space.

**Only the owner may use it**, because it can do all that the owner can, and a
browser also opens the pages of strangers. [access.rs](../src/page/access.rs)
takes care of this:

1. `mulo open` gives the browser an address that ends with a code. The code
   works once, and for a minute.
2. The page exchanges it for a key, which it remembers until its tab is closed.
   Without the key, the node tells nothing and does nothing.
3. The node only listens to this computer, and only to programs of its owner.

If this Linux runs inside Windows, it does not know who started the programs
there, so for them the key has to be enough. [windows.rs](../src/windows.rs)
finds out whether it does, and opens things in the programs of Windows.

**To be there without a terminal**, `mulo install` adds Mulo to the menu of
programs and makes its node a service of systemd. This is in
[install.rs](../src/install.rs). A program that was just unpacked first moves to
where its owner's programs are, because the other folder will be deleted.
[desktop.rs](../src/desktop.rs) opens the browser and the folder with the
results, and shows notifications.

## Stopping

A job stops when it ends, when its owner cancels it, or when the node stops.

There is no code that cancels a job step by step. Everything a job started is
owned by its scheduler, so dropping the scheduler drops it all: conversations
close, and each worker that notices drops its container. The same happens when
a worker disappears, seen from the other side.

This is why several types have a `Drop` with a purpose: `Container` removes
itself, `Turn` frees its part of the machine, `Reservation` lets the store
delete files again.

A node that crashes drops nothing, and Docker goes on without it. So when the
node starts again, it first removes the containers that carry its label. Docker
may still be creating one that the node asked for just before the crash. That is
why the node goes on looking for a minute, and why a second label tells the
containers of a crash from those of now.

## Old jobs

What our owner writes about a job is in [notes.rs](../src/notes.rs), which also looks
for the jobs with certain words. The node does the search for the page too, so both
find the same.

[cleaning.rs](../src/cleaning.rs) frees the space that results take. Before it deletes
anything, `give_up_results` in `jobs.rs` makes sure that nobody needs them, and tells
the diary that the job cannot go on any more. From then on no other job can begin to
use them. It only deletes what `saving.rs` has written, file by file, because our owner
may have put something else in the same folder.

## Going on after a stop

A node may stop at any moment: its owner logs out, Mulo is updated, the power is
cut. So [diary.rs](../src/diary.rs) keeps on the disk which jobs there are, what
our owner has chosen for each of them, the files that it started with, what is
done, and how much work this was.

**What counts as done.** If the units are independent, each one whose results
are saved. In a training only whole rounds count, because what a round leaves is
all that the next one needs. The round that was interrupted starts again from
its beginning. On the same kind of machine a unit always gives the same result,
so the training ends as if nothing had happened.

**In which order.** `saving.rs` puts the results on the disk first, and only
then tells the diary that they are done. When it has to delete some, it tells
the diary first. So whenever the node stops, at worst something is done twice.
A training that goes on also looks again at whether its last round was the best,
because the node may have stopped before it could say so.

**By itself.** When the node starts, `go_on` in `jobs.rs` takes up the jobs that
have not ended. They use the manifest, the scripts, the inputs and the libraries
that they were sent with, whatever has happened to those files since. Only if
the disk has lost or damaged the copies in the store are they read again. First
the jobs give the machines that may help half a minute to arrive, because a node
that has just started has not found them yet.

**When our owner says so.** `resume` takes up a job that has ended: it failed,
was cancelled, or is done but could do more rounds. This time the manifest, the
scripts and the inputs are read again, because our owner may have corrected
them. Our owner may also choose other machines, or split the rest in another way.

## When something goes wrong

| What happens | What the scheduler does |
|---|---|
| A worker disappears | Its unit goes back to the ones still to do. Once the worker is back, it helps again |
| The worker that does a whole training disappears | The job waits for it for a minute, because it may [be going on](#going-on-without-the-requester). Then it goes on elsewhere, unless our owner has chosen that machine |
| We are switched off, asleep or without a network | The same worker goes on by itself, for as long as its owner wants. When we are back, we collect what it has done |
| That worker starts again in the meantime | It goes on from its last whole round |
| What a worker has done by itself is wrong | None of it counts, and the job goes on from the last round that we had |
| A worker fails twice in a row | It gets nothing for a minute, and the reason is shown. Each time that it fails again, it rests for twice as long, up to an hour |
| A worker gives a wrong result | It gets no more units of this job. Its unconfirmed units are done again, and it loses its credit |
| A worker is there, but stuck | The same as if it had failed, once a time limit has passed |
| Its owner takes a worker back, stops its node or unplugs it for longer than two minutes | The unit goes back to the ones still to do, and nobody is blamed |
| A worker is lent for a shorter time than a unit takes | It is left out, and the reason is shown, until it is lent for longer |
| A unit fails | It is tried once more, then the job stops and says why. The results of the other units stay |
| A unit fails twice, and only on one machine of someone else | That machine gets no more units of this job, and the unit is tried elsewhere |
| A unit leaves no state, or one that cannot be averaged with the others | The same as if it had failed. The right states are like those of our own machine or, if it has made none, like most of them |
| A second opinion fails | The result that we have stays, and someone else is asked for an opinion |
| The disk of a worker is almost full | Its units stop, because the last 2 GB are for its owner. They start again elsewhere |
| A worker cannot run the job, for example because it lends too little memory or does not allow a library | It is left out, and the reason is shown. It is asked again every minute, in case its owner has changed this |
| The files of other units leave a worker no room for those of one more | It is asked again as soon as one of its units ends, or after a minute |
| Nobody can run the job | It waits for another node to arrive |
| The job that makes one of its inputs fails or is cancelled | The job stops and says so. Our owner can resume it later |
| Another node has a version of Mulo that does not understand ours | They do not connect, and `mulo peers` says to update both |
| A friend shows receipts that do not fit those it showed before | Its work for our other friends stops counting here, and theirs for it. `mulo credits` says why. Jobs go on as usual |
| The machine chosen for the job is away | It waits for that machine, until our owner moves the job elsewhere |

A machine that loses power cannot say goodbye. It counts as gone after 15
seconds of silence.

## What a node keeps on disk

By default in `~/.local/share/mulo`, which only its owner can read. A node locks
this folder while it runs, so there is never a second one.

| Name | Content |
|---|---|
| `identity.key` | The secret key that proves who this node is |
| `settings.toml` | What the owner lends |
| `ledger.sqlite` | The nodes that the owner trusts, how to wake them, how reliable they have been, the credit of each, and the receipts that this node has signed |
| `jobs.sqlite` | The diary: the last 50 jobs and those with a note, how far each of them has got, and the last that it said |
| `errands.sqlite` | The notebook: the trainings that others have left here, and what they have not collected yet |
| `files/` | The store. What nobody needs any more is deleted after a week, and when it is full, the files used least recently |
| `units/` | The inputs of the units that are running |
| `images.json` | What the node has found out about each image: how fast this machine is with it, and which Python it has |
| `libraries.json` | Which files the libraries of the last jobs consist of. The files are in the store |
| `control.sock` | Where commands reach the running node |
| `earlier-…/` | The key, the settings and the ledger that were here before a `mulo restore` |

A node cannot do without the first four, so [files.rs](../src/files.rs) takes
care of them. A power cut cannot leave half of one. If one is damaged the node
does not start, and says which one it is and what to do.

The files in the store are only copies. An old disk may damage them too, so the
node reads those from before it started once more, when somebody first needs
them. A damaged one counts as missing, and comes again.

## Tests

| Command | What it tries |
|---|---|
| `cargo test --lib` | Each module by itself |
| `cargo test --bin mulo` | The commands that the README and these pages tell people to type |
| `cargo test --test simulated` | Whole jobs on several nodes that are really connected, but only pretend to compute, thanks to [fake.rs](../src/runner/fake.rs). Some of them cheat |
| `cargo test --test local -- --ignored` | Real containers: the U-Net, the limits, what a unit is not allowed to do, a library from PyPI, and a training whose node is killed |
| `scripts/check-discovery.sh` | Two real nodes that lose the network and find each other again, and that are unplugged |

The simulated tests also use the page as a browser would, but they do not look
at it. After changing something in `page/`, run `mulo open` and look.

Some of them measure time, which means nothing on a computer that stops in the
meantime. If that happens they start again, thanks to
[steady.rs](../tests/simulated/steady.rs).

Others send a node messages and files that
[damage.rs](../tests/simulated/damage.rs) has spoiled at random, in thousands of
ways. They are the same ones every time, so that a mistake can be found again.
This tries others:

    FIRST_CASE=50000 cargo test damaged

GitHub runs all of them at every push, as
[checks.yml](../.github/workflows/checks.yml) says.

## The site

These pages are also a site, which GitHub publishes whenever one of them changes.
Nobody writes anything twice: [site.py](../scripts/site.py) puts the pages
together, and sends the links to the source code to GitHub. If a link leads
nowhere, it says so and stops. Then [mdBook](https://rust-lang.github.io/mdBook/)
turns the pages into a site. The folder [site](../site) has their order and how
they look, and [site.yml](../.github/workflows/site.yml) says how it is all done.

To see the site on your own computer, install mdBook and run:

    python3 scripts/site.py
    mdbook serve --open target/site

## Publishing a version

Whoever only wants to use Mulo needs a single file, which
[package.sh](../scripts/package.sh) makes. It holds the program, the guide, the
examples, the [license](../LICENSE) of Mulo, and those of the libraries inside
the program, which [licenses.py](../scripts/licenses.py) collects.

To publish a version, first see whether GitHub can make the file, with
`gh workflow run package.yml`. This publishes nothing. Then write the number of
the version in `Cargo.toml` and run `cargo build`, which copies it to
`Cargo.lock`. Commit both, and give the number to a tag too:

    git tag v0.2.0
    git push origin main v0.2.0

When the tag arrives, [package.yml](../.github/workflows/package.yml) makes the
file and adds it to the releases. It builds the program inside Ubuntu 22.04,
because a program needs a system that is not older than the one where it was
built. If the repository is private, so are its releases.
