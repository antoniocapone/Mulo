"""Checks a network that came back from another machine.

Mulo runs this on the requester's own machine and puts the state in /in/result,
next to what the unit received. If the check fails, here by leaving with a
reason, the state is thrown away and someone else trains again.

It refuses what would ruin the training. It cannot notice that a few steps are
missing, nor that the first rounds went badly: there an honest network finds
almost nothing either.
"""

import sys
from pathlib import Path

import quiet  # Before ultralytics.
import torch

from dataset import TEMPORARY, describe_dataset
from state import FILE_NAME, load_weights, load_yolo
from work_unit import DEVICE, INPUTS

# How much mAP50 a round may lose. An honest training can lose 0.2 in a single
# epoch, and win it back in the next.
MOST_LOST = 0.3
# Measuring it on more would take too long on a machine without a GPU.
MOST_PICTURES = 200


def measure(state: Path, dataset: str) -> float:
    """Returns the mAP50 on pictures that the training does not learn from."""
    metrics = load_yolo(state).val(
        data=dataset,
        fraction=[1.0, MOST_PICTURES],
        device=0 if DEVICE == "cuda" else "cpu",
        project=str(TEMPORARY),
        plots=False,
    )
    return float(metrics.box.map50)


def find_fault(before: Path, after: Path) -> str | None:
    """Returns what is wrong with a network, given the one that its round began with."""
    weights = load_weights(after)
    if not all(tensor.isfinite().all() for tensor in weights.values()):
        return "the network holds something that is not a number"
    if not before.exists():
        return None
    if all(torch.equal(tensor, weights[name]) for name, tensor in load_weights(before).items()):
        return "the network has not changed"

    dataset = describe_dataset()
    was, now = measure(before, dataset), measure(after, dataset)
    if now < was - MOST_LOST:
        return f"mAP50 on other pictures went from {was:.3f} to {now:.3f}"
    return None


if __name__ == "__main__":
    # To leave with a text is to fail. Without a fault there is none.
    sys.exit(find_fault(INPUTS / "state" / FILE_NAME, INPUTS / "result" / FILE_NAME))
