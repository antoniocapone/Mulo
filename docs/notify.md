# Get a message when a job ends

A notification on the screen is of little use if you are not at home. So Mulo can
run a command of yours whenever a job ends, and the command can send a message to
your phone, write an e-mail, or put the best network where you need it.

Mulo itself never contacts anyone outside your network. Only your command does,
if you choose one that does.

## Choose the command

Write it between single quotes, or your shell replaces the variables at once:

    mulo notify 'curl -fsS -d "$MULO_NEWS" ntfy.sh/a-name-hard-to-guess'

Then try it. This runs it at once, for a job that does not exist, and shows what it
prints:

    mulo notify --try

To see which one you have chosen, and to remove it:

    mulo notify
    mulo notify --never

You can only choose it in the terminal. The page shows it, but cannot change it,
because this command can do all that you can.

## When it runs

- **When a job is done or has failed**, however short it was. Not when you cancel
  it, nor when you close Mulo, because then the job goes on later.
- **It has a minute.** After that it is stopped.
- **If it goes wrong**, nothing happens to the job. The log of Mulo says why:

      journalctl --user -u mulo

It runs in your home folder with `sh`, which does not read the settings of your own
shell. If it does not find a program, write its whole path.

## What it can use

| Variable | For example |
|---|---|
| `MULO_NEWS` | `Job 12, unet-train, is done: the best loss is 0.0412` |
| `MULO_JOB` | `12` |
| `MULO_NAME` | `unet-train` |
| `MULO_END` | `done` or `failed` |
| `MULO_REASON` | Why it has failed. Otherwise it is empty |
| `MULO_RESULTS` | The folder with the results |

When you only try the command, the folder does not exist.

## Examples

**On your phone, with [ntfy](https://ntfy.sh).** Install its app, choose a name that
nobody can guess, and add it there. You need no account:

    mulo notify 'curl -fsS -d "$MULO_NEWS" ntfy.sh/a-name-hard-to-guess'

**On Telegram.** Ask [BotFather](https://t.me/BotFather) for a bot, and write its
token in a file that only you can read, here `~/.telegram-token`. Then write
something to your bot, and put the number of your chat where this says 123456:

    mulo notify 'curl -fsS -d chat_id=123456 --data-urlencode "text=$MULO_NEWS" "https://api.telegram.org/bot$(cat ~/.telegram-token)/sendMessage"'

**By e-mail**, if this computer can already send it with `mail`:

    mulo notify 'echo "$MULO_RESULTS" | mail -s "$MULO_NEWS" you@example.com'

**The best network in a folder of its own**, if the manifest [says which one that
is](manifest.md#its-best-round):

    mulo notify 'if [ "$MULO_END" = done ]; then mkdir -p ~/networks && cp -r "$MULO_RESULTS/best" ~/networks/"$MULO_JOB"; fi'

**Several things at once** fit better in a script of your own. It gets the same
variables:

    mulo notify '~/bin/after-a-job.sh'

## What to be careful about

- **Others may read the message.** Whoever knows or guesses the name that you use
  with ntfy reads all that arrives there, and the service itself can too. The
  message has the name of the job in it, and the reason if it has failed.
- **Do not write secrets in the command**, such as a token or a password. It is in
  the settings of Mulo, in its backups, and on the page. Keep them in a file that
  only you can read, as in the example with Telegram.
- **Always put the variables between double quotes.** The reason may contain words
  of someone else, and a name may begin with a dash. `MULO_NEWS` always begins with
  a word of Mulo, so no program takes it for an option.

## If your computer is switched off

[Another machine may do a training alone](share.md#switch-your-machine-off) while
yours is off. If it is yours too, it can tell you when it is done. Choose a command
there as well:

    mulo notify --for-others-too 'curl -fsS -d "$MULO_NEWS" ntfy.sh/a-name-hard-to-guess'

- It runs only if the machine that sent the training is away at that moment.
  Otherwise that one tells you.
- `MULO_JOB` and `MULO_RESULTS` are empty. The results wait there until your
  computer collects them, and then its own command runs too.
