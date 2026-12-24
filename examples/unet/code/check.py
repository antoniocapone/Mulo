"""Checks a checkpoint that came back from another machine.

Mulo runs this on the requester's own machine and puts the checkpoint in
/in/result, next to what the unit received. If the check fails, here by leaving
with a reason, the checkpoint is thrown away and someone else trains again.

It refuses what would ruin the training. It cannot notice that a few steps are
missing. For that, another machine of the same kind has to repeat the unit, and
Mulo takes care of it when there is one.
"""

import sys

import torch

import checkpoint
import work_unit
from pictures import evaluate, load_pictures
from unet import UNet

# How large the loss may be at the end of a round, compared to its beginning.
# The first round starts from a network that knows nothing, so it helps a lot.
# Later the loss goes up and down, and an honest round can end a little worse.
MOST_AFTER_THE_FIRST_ROUND = 0.5
MOST_AFTER_ANOTHER_ROUND = 1.25


def main() -> None:
    torch.manual_seed(work_unit.SEED)
    model = UNet().to(work_unit.DEVICE)
    most = MOST_AFTER_THE_FIRST_ROUND
    previous_round = work_unit.INPUTS / "state" / checkpoint.FILE_NAME
    if previous_round.exists():
        checkpoint.load_checkpoint(previous_round, model)
        most = MOST_AFTER_ANOTHER_ROUND

    unseen_pictures = load_pictures("test")
    before = evaluate(model, *unseen_pictures)["loss"]
    checkpoint.load_checkpoint(work_unit.INPUTS / "result" / checkpoint.FILE_NAME, model)
    after = evaluate(model, *unseen_pictures)["loss"]

    if after == before:
        sys.exit("the network has not changed")
    # Written this way around, it also refuses a loss that is not a number.
    if not after <= before * most:
        sys.exit(f"the loss on unseen pictures went from {before:.4f} to {after:.4f}")


if __name__ == "__main__":
    main()
