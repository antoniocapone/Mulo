"""Reads the pictures drawn by make_data.py and scores a model on them."""

from pathlib import Path

import numpy as np
import torch
from torch.nn import functional

from work_unit import DEVICE, INPUTS


def load_pictures(name: str) -> tuple[torch.Tensor, torch.Tensor]:
    """Returns images and masks as numbers between 0 and 1.

    They are all that this unit has got. Others may have got other files.
    """
    images = join_files(INPUTS / name, "images")
    masks = join_files(INPUTS / name, "masks")
    return as_network_input(images) / 255, as_network_input(masks)


def join_files(folder: Path, kind: str) -> np.ndarray:
    return np.concatenate([np.load(path) for path in sorted(folder.glob(f"*.{kind}.npy"))])


def as_network_input(pictures: np.ndarray) -> torch.Tensor:
    """Adds the channel dimension that convolutions expect."""
    return torch.from_numpy(pictures).unsqueeze(1).float().to(DEVICE)


@torch.no_grad()
def evaluate(model: torch.nn.Module, images: torch.Tensor, masks: torch.Tensor) -> dict[str, float]:
    """Scores the model: a perfect one has loss 0 and overlap 1.

    The overlap (intersection over union) is the number of pixels that are
    marked both by the model and in the mask, divided by those marked by either.
    """
    scores = model(images)
    marked, wanted = scores > 0, masks > 0
    overlap = (marked & wanted).sum() / (marked | wanted).sum()
    loss = functional.binary_cross_entropy_with_logits(scores, masks)
    return {"loss": loss.item(), "overlap": overlap.item()}
