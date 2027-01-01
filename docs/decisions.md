# Decisions

What we chose while building Mulo, and why. [The idea](ideas.md) explains what all
this is for, and [Measurements](measurements.md) has the numbers behind some of
these choices.

| Decision | Reason |
|---|---|
| The node is written in Rust | One fast program with no runtime to install |
| A job is a set of scripts run in a container | Any network and any library works, not only language models |
| Training and inference from the start | Both are the same thing: work units that read files and write files |
| The requester coordinates its own job | No central server, and nobody else has to be trusted with it |
| `iroh` for connections | Every node is a cryptographic key, and all traffic is encrypted |
| mDNS to find nodes | Firewalls usually let it through. We tested a multicast group of our own and LocalSend's: `ufw` drops both |
| Every machine says its own name to those that it connects with | What is heard on the network proves nothing, so there a stranger could rename a machine that we trust |
| Every node keeps its own accounts. What its friends say can only add to them | There is no global score to forge, and inventing identities earns nothing, because no friend has worked with them |
| Every receipt names the one before it | Whoever hides or changes one is noticed. A blockchain would also make everyone agree, but here every node only decides about its own machine. [ConTrib](https://repository.tudelft.nl/record/uuid:8d215977-e879-4697-a545-1192765dcb47), from the university of Delft, is built in a similar way: 86,000 volunteers have created 137 million records with it |
| A job can bring libraries, and its own node gets them | Otherwise every library would need a new image on every machine. This way units still have no network, and all machines use the same files |
| Each owner allows libraries by name | Jobs change more often than images, and owners should know what their machine is used for |
| The author of a job says which data to divide, with a pattern such as `pictures/*` | A node does not know what a job computes, so it cannot tell what each unit is going to read |
| The machines for a job are chosen when it is sent, not in its manifest | Names of machines only mean something on one network, while a manifest can be given to anyone |
| A job that only one machine at a time can do goes where it ends first, and waits for those that were sent there before | A fast machine may be done with three of them before a slow one is done with one. If they took turns there, the first ones would end later, and the last one no sooner |
| Its owner can put one before the others, but it waits for the round that is running | A training of five minutes should not wait for one that takes all night. But a round that is interrupted is lost, and it may have been nearly done |
| Such a job moves only between two rounds, and only if elsewhere the rest takes less than half the time | We can only guess how fast a machine will be with a job that it has never done. If a small gain were enough, jobs would jump back and forth, and their files with them |
| A machine that does a whole training knows how to go on without whoever sent it, but only does so if they lose sight of each other | Most people switch their laptop off at night. As long as it is there, it decides about each round, so nothing has to be decided in two places |
| Whoever closes a conversation no longer wants the unit, but whoever loses the connection still does | A computer that falls asleep, or leaves the network, cannot say goodbye. It should not lose hours of work for this |
| If a machine disappears, its training waits for a minute before it goes on elsewhere | It may only have lost the network, and be still at work. But it may also be broken, and then nobody should have to notice it for the job to go on |
| If others have gone on with a training in the meantime, what the first machine did by itself is thrown away | We could keep whoever has got further. But then two machines would do the same work for hours, and one of them always for nothing |
| Of the states of the rounds that a machine does by itself, it keeps the last one and the best one | A network may take gigabytes, and nobody needs the others |
| A machine works for whoever is away for a day, unless its owner chooses otherwise | Whoever does not come back does not pay either. But if every owner had to allow it first, nobody would find it when they need it |
| A round that a machine does by itself is on its disk before the next one begins. While the requester is there, it is not | The requester writes it down itself. To do it twice would only wear out the disk |
| A job that waits for its turn on another machine is left there in advance | Otherwise that machine would do one training at night and then nothing. If the training goes elsewhere in the end, its files have travelled for nothing, which costs less |
| A job that needs what another one makes can be left with the same machine, but it only counts if it has begun with the files that we have in the end | That machine takes the network that it has trained itself, before we have seen it. If we refuse the network, whatever was done with it is of no use either |
| Trainings that wait are done one after the other, in the order of whoever sent them | That is what happens when their requester is there. Taking turns would only make the first ones end later |
| Rounds that a machine has done by itself get no second opinion | To repeat them, someone else would need the state of each, and as much time again |
| How long a job takes is guessed from the last time that the same manifest was sent, until its own first round is over | A node does not know what a job computes, but whoever trains a network sends it again and again, with small changes |
| A job stays where it is if it would have to wait on the machine that its owner moves it to | The round that is running would be lost for nothing. Whoever wants this all the same can cancel the job, and resume it there |
| Whoever sends a job can split it into another number of units, but only if it has rounds | There every unit does the same with other data, so any number will do. The script of units that are independent may need exactly as many as its author has written |
| A machine says in which part of its time it would work for whoever asks | Only its own node knows who else is there, and what it owes them. A friend can guess from this that someone else is using the machine, but it could already tell from how long it waits for a turn |
| All that a job says goes to a file next to its results, not among them | A folder of results can be what another job works on, and that job would take the file for data |
| Every attempt at the same job has a folder of its own | What is there may have taken hours, and whoever changes a setting wants to compare the results with those of before |
| A job can use what another one leaves by naming its manifest, as in `train.toml/best`. This means the last attempt | A path such as `results/unet-train/best` belongs to the first attempt. Whoever trained again would go on using the old network, and might never notice |
| A job stops if the one that it waits for fails | It could go on waiting until our owner has solved the problem. But then a mistake made in the evening would keep the computer awake all night |
| Results are never deleted by themselves, only when our owner has seen how much space they take and says which | They may have taken days, and a node cannot know which ones still matter |
| When results are deleted, the metrics stay | They take no space, and they are what one looks for months later: whether something was already tried, and how it went |
| Every job leaves a recipe next to its results: the scripts that it has used, and a manifest that sends them again | Scripts change all the time, and soon nobody would know any more how a network was made |
| A recipe has a checksum of the data, and not the data | They may fill the disk, and they seldom change. But if they do, whoever does the same again should know |
| A recipe names the exact libraries in `versions`, and not in `libraries` | Owners allow libraries by name. Whoever has allowed timm would have to allow all that it needs as well |
| After a stop, a training goes on from its last whole round | What a round leaves is all that the next one needs, so scripts do not have to know how to save themselves |
| A node whose key or ledger is damaged does not start, and says what to do | It could make a new key and go on, but as a stranger to its friends, and nobody would know why its credit is gone |
| Owners get their machine back at the time they said, even if a unit of someone else is running | They decide about their machine, and a unit may take an hour. The others know that time in advance, and give the machine only what should end before |
| A node says for how long it is still lent, not until what time | Two clocks may disagree |
| A job keeps the computer awake, but not if another machine can do the rest of it alone, nor if its owner chooses to suspend it, nor on its battery | Whoever closes the lid wants the job to go on. Whoever suspends the computer, or takes it away in a bag, does not. If nothing would stop, there is no reason to stay awake. systemd could also refuse to suspend it, but then a job would decide instead of its owner |
| Others may wake a computer only if its owner has said so, in the hours in which it is lent, and once for each job | It may be in somebody's bedroom. And whoever puts it back to sleep should not have to do it again and again |
| A job wakes others only after half a minute, unless nobody else can do it | Many jobs are over before another computer is awake |
| A node deletes the files that no job has used for a week, and has no setting for this | Much of what it keeps belongs to others, who should know how long it stays there, whoever the owner is |
| The speed between two machines is measured on the files of jobs, and tested on purpose only if an owner asks | A test keeps the line busy for some seconds. This is a small price for whoever wants to know, but not one to pay every now and then for nothing |
| Whoever receives the bytes of a test asks for them and measures | Whoever sends them also counts those that only fill the buffers along the way. And bytes that nobody has asked for would still be travelling when the test is over |
| The graphical interface is a page in the browser, served by the node | Every computer has a browser already, and the page is a few plain files that anyone can read |
| The page and the terminal give the same commands, except `mulo notify` | Whatever one can do, so can the other. But the command that runs when a job ends can do anything with the computer, so whoever got into the page must not be able to choose it |
| Mulo sends no messages itself, but runs a command of its owner | There are many ways to reach a phone, and all go through somebody else's computers. Which one to trust is for the owner to decide |
| `mulo new` copies a small training that works, which is inside the program | Whoever begins can try it before changing anything, and the tests run it too |
| Whoever sent a job can watch what its scripts print, but cannot type anything | Typing would be a door to someone else's machine. And a script that waits for an answer would stop a training as soon as nobody is looking |
| The owner of the machine where a script runs is not shown what it prints | It may say much about the data of whoever sent the job. Nothing keeps owners from finding it out, because the machine is theirs, but Mulo does not do it for them |
| A job that waits is tried for a minute on the machine of whoever sent it, not on the one where it will run | That one is busy, and the others who wait for it have done nothing wrong. Most mistakes, such as a wrong name, go wrong everywhere |
| The values to try are written in the command, and each one gets a job of its own | A job can wait, move, fail and be resumed by itself already. Whoever sends it knows which values make sense, and Mulo does not need to know what they mean |
| A job only says how much memory of the GPU must be free, and nothing enforces it | Neither Docker nor the driver of an ordinary NVIDIA card can limit it. To look when the turn comes is enough to stay out of the way of a game |
| A script writes how good its result is in a file, `metrics.json` | Every script prints in its own way, so a node would have to guess what the numbers mean |
| A training can also keep the state of its best round, if its manifest says which number matters. But it always goes on from the last one | A node does not know what a job computes, so only its author can say what makes a network good. The numbers may come from the machine of someone else, so they do not decide where a training goes |
| They decide when a training ends only if its manifest says how patient to be. An early end is a good end, but a number that is not finite is a mistake | Whoever has found the best network does not want to wait for the last round. But from a loss of `NaN` there is no way back, so whoever sent the job has to change something |
| How long a job still takes is worked out from the units and rounds that are done, and nothing else | A node does not know what a job computes, and every script says in its own way how far it has got |
| The memory of a unit is measured without the files that Linux keeps at hand | They fill all the room that there is, so every job with enough data would seem to need more than it has |
| A notification says that a job has failed, but not why | The reason may contain words of another machine, and some desktops read notifications as HTML |
| On Windows, Mulo runs in the Linux that Windows can have inside, WSL2 | Containers need a Linux in any case. One program for all is easier to understand than two |
| Every machine builds the image itself, from a recipe inside the program | A finished image is 1.6 GB, or much more for a GPU. Its parts come from those who make them, so nobody has to pass it on |
| Only a command of the owner builds the image, never a node by itself | It downloads much from the Internet, which should not happen without anyone knowing |
| Mulo is under the GNU General Public License, version 3 or later | Whoever lends a machine runs the work of others on it, so they must always be able to read the program that does it, even when someone else has changed it |
| The examples have no conditions at all (MIT-0) | They are there to be copied into scripts of every kind, which stay of those who write them |
| The program for everybody is built on Ubuntu 22.04 | It then needs no system newer than 2022. Built on a new one, it prints a warning on an old one every time |

## Not in this version

- **The Internet and unknown nodes.** They need stronger isolation, such as
  gVisor, and more patience with slow lines: files that travel at less than 500
  KB per second are given up.
- **One account for all the machines of an owner.** Credit belongs to a machine.
  What a pc has earned does not help the jobs that its owner sends from a
  laptop.
- **Comparing the receipts of a friend with those that others have read.** A
  node that keeps two lists, and shows each to different friends, is not found
  out.
- **macOS, and processors other than those of Intel and AMD.**
- **Using the page from another device.**
- **Images brought by jobs, and networks split across machines.**
- **Saving an interrupted unit halfway.** It starts again from its beginning, so
  with short units there is less to lose.
- **Moving a unit in time.** If it turns out that it will not end before its
  machine is taken back, it goes on until then, and only then starts elsewhere.
