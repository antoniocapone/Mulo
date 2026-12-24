"""Finds the ellipses in new pictures with a trained U-Net.

Units share the pictures like dealt cards: with four units, unit 0 takes
pictures 0, 4, 8 and so on. That way every picture is done exactly once.
"""

import json

import numpy as np
from PIL import Image

import checkpoint
import work_unit
from pictures import evaluate, load_pictures
from unet import UNet

PICTURES_IN_PREVIEW = 8


def save_preview(images: np.ndarray, wanted: np.ndarray, marked: np.ndarray) -> None:
    """One row per picture: the image, the right answer, the model's answer."""
    rows = [np.hstack(row) for row in zip(images, wanted, marked)]
    preview = np.vstack(rows[:PICTURES_IN_PREVIEW]) * 255
    Image.fromarray(preview.astype(np.uint8)).save(work_unit.RESULTS / "preview.png")


def main() -> None:
    model = UNet().to(work_unit.DEVICE)
    checkpoint.load_checkpoint(work_unit.INPUTS / "weights" / checkpoint.FILE_NAME, model)

    images, masks = load_pictures("test")
    images = images[work_unit.UNIT :: work_unit.UNITS]
    masks = masks[work_unit.UNIT :: work_unit.UNITS]

    marked = (model(images) > 0).cpu().numpy()[:, 0]
    np.save(work_unit.RESULTS / "masks.npy", marked.astype(np.uint8))
    save_preview(images.cpu().numpy()[:, 0], masks.cpu().numpy()[:, 0], marked)

    metrics = {"pictures": len(images), **evaluate(model, images, masks)}
    (work_unit.RESULTS / "metrics.json").write_text(json.dumps(metrics))
    print(f"{len(images)} pictures: overlap {metrics['overlap']:.3f}")


if __name__ == "__main__":
    main()
