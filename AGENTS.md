# Working on Mulo

Mulo lets machines on a local network share computing power for neural
networks. Read `docs/architecture.md` first: it follows one job through the
code. `docs/ideas.md` explains what we are building, and `docs/decisions.md`
why it is built this way.

## Language

Everything in this repository is in English: code, comments, messages, tests,
commits and documentation.

## Code a person can read

Being easy to understand matters as much as being correct.

- **One file, one responsibility.** Each module opens with a few lines saying
  what it does and why it exists.
- **The same words everywhere.** A *requester* sends a *job*. A *worker* lends
  its machine. A job is split into *work units*, sometimes repeated in
  *rounds*. Verified work earns *credit*, recorded in a *receipt*. No
  abbreviations.
- **Plain Rust, Python and JavaScript.** Short functions, no macros of our own,
  no abstraction before it has two real uses. The page has no framework and
  nothing to build.
- **Comments say why**, not what.
- **Tests read like sentences**, for example
  `a_newcomer_is_served_even_when_others_have_more_credit`.
- **Errors help.** They say what happened and what to do about it.

Before finishing a change, reread it as someone seeing it for the first time.
If a part would need explaining, rewrite it.

## Rules that keep nodes safe

- The node must never know or care what a job computes. Any program that reads
  `/in` and writes `/out` is a valid job.
- Work units run other people's code. Never loosen the container restrictions
  in `src/runner/docker.rs` to make a job work.
- Only the container in `src/runner/pip.rs` reaches the network. It must never
  run code that comes from a job or a library.
- A node never builds or downloads an image. Only commands of its owner do:
  `mulo prepare`, and `mulo install` where there is no image yet.
- Results are data. Never load a format that can carry code, such as pickle.
- The page can do all that the owner can, except choose the command of
  `mulo notify`, which runs outside the containers. Without the key, the node must
  tell nothing and do nothing.
- The names of machines, jobs and libraries are written by other people. The
  page adds them as text, never as HTML.

## Checks

GitHub runs all of them at every push.

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test                              # fast, needs nothing installed
    cargo test --test local -- --ignored    # needs Docker, torch image, PyPI
    scripts/check-discovery.sh              # needs the first two, and a build
    python3 scripts/site.py                 # every link in the documents works
