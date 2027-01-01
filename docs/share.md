# Share with other machines

[The first page](../README.md#use-more-machines) shows how two machines begin to
trust each other. This one says what comes after: which machine does what, who can
see what, how much you lend, and what you get back.

## See what the others are doing

`mulo peers` shows who is there, until when each machine is lent, and how fast
files travel to it and from it. Below, each machine says what it is and how busy:

    pc                   17f2-81f4-11e8-6651  trusted, connected, lent until 23:30, 11 MB/s to it
        NVIDIA GeForce RTX 3060, 12 GB · AMD Ryzen 5 5600X · lends 8 of 12 CPUs, 16 GB of 32 GB
        now: GPU 97%, 4 GB free, 71 °C · processor 12% · 20 GB of memory free · 1 unit running

The page shows the same, and keeps it up to date. Machines only measure
themselves while somebody looks, so a GPU that nobody uses can go on resting.

A job with large files to send says how it is going:

    unit 0 on pc: sending files, 330 MB left, at 11 MB/s

## Find out how fast the lines are

To know before you send anything, let Mulo test the lines. It takes some seconds
for each machine, and shows the fastest first. The page has a button for it:

    $ mulo speed
    pc                    94 MB/s to it     91 MB/s from it   answers in 0.4 ms
    tablet                11 MB/s to it      8 MB/s from it   answers in 5 ms

`mulo speed pc` only tests the line to the pc. The two machines send each other
bytes that mean nothing, in one direction and then in the other, until the speed
is steady. Nothing is read from a disk or written there, so with a slow disk
files take longer than this.

Mulo only does this when you ask, and never while the files of a job are
travelling, because it would slow them down. A machine that is not lent at the
moment is left alone. What the test has found is remembered until files travel
again, and helps to [choose where a training goes](#choose-where-a-job-goes).

## Give your machine a name

A machine is called like the computer, unless you choose another name. Click on
the one that its page shows, or run this on it:

    mulo rename "office pc"

The others see the new name at once, or when they are back.

What you call the machines of others is up to you. With the pencil next to a
name, or with this command, you give it a nickname that nobody else sees:

    mulo nickname pc attic

`mulo peers` shows it as `attic (pc)`, and from now on you can write
`--on attic`. It keeps the nickname even if its owner renames it. To take it
back, leave it out: `mulo nickname attic`.

## Choose where a job goes

If you say nothing, Mulo chooses. A training [that is not
split](manifest.md#how-to-split-it) goes to the machine where it ends first. What
counts is how fast each machine is, how much of it is for you, what it already
has to do for you, and how long the files travel, if anyone knows. So three
trainings may all go to a fast machine, one after the other, and never to a slow
laptop. The units of any other job go to all machines at once.

To see what each machine could do for a job, before you send it:

    $ mulo where train.toml
    pc                   after job 11, done in about 50 minutes
    laptop               free, done in about 7 hours
    tablet               not around, but a job wakes it if it is asleep

    Mulo would choose pc now. To choose by yourself, add "--on MACHINE" to "mulo submit".

These times are a guess, from what the same manifest has needed before. If you
have never sent it, you see how fast each machine is, compared with yours.

You can also decide by yourself. The job then waits for that machine, even if it
is not around. With more than one `--on`, it uses only those:

    mulo submit train.toml --on pc

And you can change your mind while the job runs:

    mulo move 12 --on laptop
    mulo move 12 --anywhere

What is done stays. Only the round that was running begins again on the other
machine, with the same files. If that machine has no time for it now, the job
stays where it is, and Mulo tells you why.

In the page, each machine has a card that says all this, and how busy it is.
Click on one to choose it. The button Move does the same for a job that is
running.

![Choosing the machine for a training](page-choose.png)

**A training may also move by itself**, but only between two rounds, and only if
elsewhere the rest takes less than half the time. If its machine is switched off
or taken back, it goes on elsewhere from its last whole round. If it only seems to
be away, the job first waits for a minute, because it may [still be at
work](#switch-your-machine-off). But if you have chosen that machine, it waits for
it.

## Switch your machine off

A training that runs on another machine goes on there without yours, and the jobs that wait
for their turn there follow. `mulo jobs` and the page say when you can leave:

    You can switch this machine off: pc goes on with jobs 12 and 13 by itself.

It makes no difference whether you switch your machine off, suspend it or carry it
out of the house. When it is back, it collects all the rounds that were done in the
meantime, with their metrics and what the scripts have printed. Of the networks it
only gets the last one and the best one.

- **This is for jobs that one machine at a time does.** Those that are split stop until you
  are back, and so do those that run on your own machine.
- **A whole chain of jobs can go on there.** One may make the data, the next one train on
  them, and a third one [try the network](manifest.md#what-other-jobs-have-made). The other
  machine takes what it needs from the jobs that it has done itself. So all of them have to
  be there, and a job can only wait for the `state` or the `best` of a training, or for a
  unit such as `unit-0`. When the one in front does not end well, those behind it do not
  begin. The last one can have several units: while you are away, that machine does one
  after the other.
- **Those that wait are done one after the other**, in the same order as if you were
  there. Their files travel in advance, which takes a moment after you send them. If the
  other machine has no room for them, Mulo tells you.
- **The rules of the other machine stay the same.** It works only while its owner lends
  it, and within the same limits. If its owner takes it back, only the round that was
  running is done again. Its owner also [decides for how
  long](#choose-how-much-to-lend) it works without you: a day, if they have not chosen.
  When that is too short for your training, `mulo jobs` says so.
- **You do not have to believe it.** The [job's own
  check](manifest.md#how-to-know-that-results-are-right) looks at the network that comes
  back. If it refuses it, the training goes on from the last round that you had.
  Nobody else has repeated those rounds, so without such a check there is only the
  word of that machine.
- **A chain has to hold here too.** If you refuse what the first job has made, or have
  changed the scripts of the next one in the meantime, what comes after that is done again.
- **That machine can start again in the meantime.** Only the round that was running is
  done again.
- **Until you are back, those rounds are only there.** They wait for you for a month. If
  the disk of that machine breaks, they are lost, and the training goes on from the last
  round that you had.

If you do not want to wait for a machine that is away, `mulo move 12 --anywhere` lets
others go on from the last round that you have. Then what it has done by itself no
longer counts, unless it is back before anyone else begins.

If it is the other machine that disappears while yours is running, Mulo waits for a
minute, and then does this by itself. It cannot know whether that machine is still at
work somewhere without a network. If so, what it does there is lost.

## Let a job come first

Trainings that want the same machine go in the order in which you sent them. So one
that takes all night would keep another waiting that takes five minutes. Put the
short one first, when you send it or later:

    mulo submit short.toml --first
    mulo first 14

It starts as soon as the round that is running there is over. A round is never
interrupted, because it would be lost. Then the long training goes on from that
round, on the same machine, unless it ends much earlier elsewhere. To see what this
changes before you send a job, use `mulo where short.toml --first`.

If job 14 needs the results of another job, that one comes first too. Of several that
you put first, the last one wins. This is only about your own jobs, not about those
of your friends, and only about jobs that one machine at a time does: the units of
the others run next to each other, so nobody waits.

In the page, the button Put first does the same for a job that waits.

## Watch what your scripts print

While a script runs on another machine, you can see what it prints as if you
were sitting there, with its colours and its progress bars:

    mulo watch 14

With Ctrl-C you stop watching, and the job goes on. When a round ends, the next
one writes below it, even if it runs elsewhere. Units that run at the same time
have a screen each, and `mulo watch 14 --screen 2` shows the second one.

In the page, this is the section Terminal. The button Terminal on your jobs, and
on the machines that work for you, leads there too. It keeps the last line in
sight, unless you go up to read something again.

![What a training prints on another machine](page-terminal.png)

You can only look: nothing that you type gets to the other machine. And only you
see it, because the node of that machine does not show it to its owner. The last
1000 lines of each screen are there until your node stops. All that a job has
said also stays [in a file](manifest.md#what-to-run), where a progress bar is a
single line, as it was in the end.

## If the machines do not find each other

There is no port to open. A firewall only has to let mDNS through, as `ufw`
does by default. Where that is not possible, `mulo peers` explains how to
connect by hand.

## Who can see what

What two machines say to each other is encrypted, and each proves who it is.
Anyone else on the network can see the name, the address and the public key of a
machine, because this is how machines find each other. They cannot see what it
is working on.

**Whoever lends you a machine can read what you send to it**, scripts and data
alike. Their node deletes it once no job has used it for a week, or earlier if
other jobs need the room, but nothing keeps them from making a copy. So send
private data only to machines whose owners may see them: name those machines
with `--on`.

**The machines that you trust see how much each of them did for you**, and on
which day, but not what the work was about. They need this to reward whoever
helps their friends.

**They also see how busy your machine is**, and so when you are using it
yourself. You can [hide this](#choose-what-the-others-see).

**Whoever you lend your machine to runs programs on it.** They run in closed
containers, which cannot reach the network or your files, and cannot take more
than you lend. But a container is not a perfect barrier, above all when it uses
a GPU, so trust only people that you know. If you change your mind, this cuts
the other machine off at once, and so does a button on the page:

    mulo distrust 17f2-81f4-11e8-6651

## Choose how much to lend

A node lends half of the machine, unless its owner decides otherwise:

    mulo share --cpus 4 --memory 8GB --hours 22-8

Changes take effect at once, and `mulo share` alone shows what is lent. Your own
jobs on this machine have the same limits, but they run at any hour. With
`--hours never`, only they do.

When you need the machine for yourself, take it back. Some notice helps the
others:

    mulo share --stop-in 10m

They see at once until when it is lent, and only give it work that should be
done by then. When the time comes, whatever they still run there stops, and
starts again on another machine. Nobody gains or loses credit for it. The
machine is then yours, even after a restart, until you lend it again:

    mulo share --hours always

The page has buttons for both. The work of others stops in the same way when the
hours that you have chosen end, and when you stop the node.

A laptop is lent only while it is plugged in. When you unplug it, the work of
others goes on for two minutes, in case you are only moving to another room, and
then stops too. To lend it even while it runs on its battery:

    mulo share --on-battery

`mulo share --only-plugged-in` takes this back.

A work unit, such as one round of a training, may take an hour at most. If a job
needs more, raise this limit on the machines that should run it, your own
included:

    mulo share --longest 6h

A training that someone has sent you [goes on](#switch-your-machine-off) even while
their own machine is off, for a day at most. You can choose another time, up to two
weeks, or that it never does:

    mulo share --alone 8h
    mulo share --alone never

What it has done stays on your disk until they collect it, for a month at most. It is
part of the space that you lend for the files of jobs.

The jobs of others may bring only the libraries that you allow:

    mulo share --allow timm einops

You do not have to guess which ones: `mulo share` and the page show who would
like to bring what. `--forbid` takes back what you have allowed, and
`mulo share --help` lists all that you can choose.

## Choose what the others see

The machines that you trust always see what yours is, how much of it you lend,
and until when. How busy it is now is up to you. At first they see all of this:

| | What they see |
|---|---|
| `processor` | How much of the processor is in use |
| `memory` | How much memory is free |
| `gpu` | How much of the GPU is in use, and how much of its memory is free |
| `temperature` | How hot the GPU is |
| `units` | How many work units run there, and how many wait |

To hide something from everybody, use the switches of the page, or for example:

    mulo share --hide processor temperature

What you hide never leaves your machine, and you lose neither work nor credit.
`mulo peers` and the page show you exactly what the others see of it. To show
something again, use `--tell`.

## Keep the computer awake

A computer that is asleep does not work, and nobody can reach it. So as long as
one of your jobs is under way, yours does not fall asleep, not even if you close
the lid. It only locks the screen then. A minute after your last job has ended,
it goes to sleep as usual.

It may also sleep if other machines can do all that is left [without
it](#switch-your-machine-off). When it wakes up, it collects what they have done.

All this is only so while the computer is plugged in. And if you choose to
suspend it, for example in a menu, it goes to sleep at once.

The jobs of others can ask for less, because you come first. If you close the
lid, the computer goes to sleep as always, and their work starts again
elsewhere. If nobody touches it, it finishes that work first.

Not all desktops are alike:

- **KDE** looks after the lid by itself. If your jobs should go on, choose in its
  settings that closing the lid only locks the screen.
- **Any other but GNOME**, such as Hyprland, does not lock the screen by itself
  during your jobs, just as during a film. And the jobs of others do not keep it
  awake.

If you lend a computer that you do not use, for example at night, tell its
desktop never to put it to sleep. Asleep, nobody would find it, unless they can
wake it.

## Wake a computer that is asleep

A computer can sleep until somebody has a job for it. The others then wake it
through the network. This only works with a network cable, and only if you allow
it. Prepare that computer once:

1. Look for "Wake on LAN" in the settings of its firmware, the BIOS, and turn it
   on. It may also be called "Power on by PCI-E", or something like that.
2. Let its network card listen while everything else sleeps. If your desktop
   uses NetworkManager, as most do, `nmcli connection` shows the name of the
   wired connection. Then run this with that name:

       nmcli connection modify "Wired connection 1" 802-3-ethernet.wake-on-lan magic
       nmcli connection up "Wired connection 1"

3. Tell its node that others may wake it. The answer says so if there is no
   cable, or if the card is not set up for this:

       mulo share --wake

From then on, a job that can go there wakes that computer. If no other machine
may do the job, this happens at once. Otherwise it happens after half a minute,
because shorter jobs are not worth it. The computer is only woken in the hours
in which it is lent, and not after you have taken it back.

Every job wakes it once at most. So if you put it back to sleep, the same job
leaves it alone. When it has nothing more to do, it goes to sleep again if its
desktop does so by itself.

A computer that is switched off is another matter: even if it starts, its node
only runs once you log in. `mulo share --no-wake` takes everything back.

## What you get back

What you lend comes back. When several nodes want the same machine, it is shared
in proportion to the work they did for its owner. What they did for the machines
that the owner trusts counts too, but half as much. `mulo credits` shows the
account with each node:

    $ mulo credits
                           did for us    used here   signed for  friends owe   share
    mac                             0           59           53            0      4%
    pc                           1035            0            0            0     71%
    tablet                          0          406          359         1047     25%

This tablet has never worked for us. But it has worked for the pc, and we owe
the pc something, so the tablet gets much more than the mac, which is new.

## Keep what your machine has earned

The others recognise your machine by a secret key, and remember what it did for
them. If its disk breaks, the key is gone, and the machine starts again as a
stranger. So save it now and then, for example on a USB stick:

    mulo backup /media/stick/laptop.tar

This file holds the key, your choices, the machines that you trust, and the
credits, but no jobs. Keep it where only you can read it, because whoever has it
can pass for your machine. You can use the same name every time. Sticks break as
well, and Mulo refuses a damaged backup, so keep a second one somewhere else.

On a new disk, or on a new computer, unpack Mulo again and then:

    ./mulo restore /media/stick/laptop.tar
    ./mulo install

Your friends have nothing to do: for them, your machine is back. But it has
forgotten what theirs did for it after the backup, so a recent one is fairer. If
you have stopped trusting a machine in the meantime, do it again.

Do not go on with the old computer as well. To the others, two machines with the
same key would be one.
