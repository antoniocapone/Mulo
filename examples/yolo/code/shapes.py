"""Draws pictures to try the example with, for a job that brings none.

Each shows some circles, squares and triangles on a colourful, noisy background,
crossed by lines that are only there to confuse. They are written as YOLO wants
them: the pictures in one folder, and in another a text file for each of them,
with a line for every shape.
"""

from pathlib import Path

import cv2
import numpy as np

# With so many corners, nobody can tell that it is not a circle.
CORNERS = {"circle": 60, "square": 4, "triangle": 3}
PICTURES = {"train": 480, "val": 96}
SIZE = 160
QUARTER = SIZE // 2


def draw_dataset(folder: Path) -> None:
    for group in PICTURES:
        draw_pictures(folder, group)
    names = "".join(f"  {number}: {name}\n" for number, name in enumerate(CORNERS))
    (folder / "data.yaml").write_text(f"train: images/train\nval: images/val\nnames:\n{names}")


def draw_pictures(folder: Path, group: str) -> Path:
    """Returns the folder with the pictures, which are the same every time."""
    random = np.random.default_rng(list(PICTURES).index(group))
    pictures, labels = folder / "images" / group, folder / "labels" / group
    pictures.mkdir(parents=True)
    labels.mkdir(parents=True)
    for number in range(PICTURES[group]):
        picture = draw_background(random)
        # At most one shape in each quarter, so that they never touch.
        corners = [(x, y) for x in (0, QUARTER) for y in (0, QUARTER) if random.random() < 0.6]
        lines = [draw_shape(picture, corner, random) for corner in corners]
        cv2.imwrite(str(pictures / f"{number:04}.jpg"), picture)
        (labels / f"{number:04}.txt").write_text("\n".join(lines))
    return pictures


def draw_background(random: np.random.Generator) -> np.ndarray:
    colours = random.integers(40, 216, size=(8, 8, 3), dtype=np.uint8)
    smooth = cv2.resize(colours, (SIZE, SIZE), interpolation=cv2.INTER_CUBIC)
    noisy = smooth + random.normal(0, 18, size=smooth.shape)
    picture = noisy.clip(0, 255).astype(np.uint8)
    for start, end in random.integers(0, SIZE, size=(4, 2, 2)).tolist():
        cv2.line(picture, start, end, random_colour(random), thickness=2)
    return picture


def draw_shape(picture: np.ndarray, corner: tuple[int, int], random: np.random.Generator) -> str:
    """Draws a shape in a quarter of the picture. Returns the line that describes it."""
    kind, corners = random.choice(list(enumerate(CORNERS.values())))
    radius = random.integers(12, 30)
    center = corner + random.integers(radius, QUARTER - radius, size=2)
    angles = random.uniform(0, 2 * np.pi) + np.arange(corners) * 2 * np.pi / corners
    outline = center + radius * np.stack([np.cos(angles), np.sin(angles)], axis=1)
    outline = outline.round().astype(np.int32)
    cv2.fillPoly(picture, [outline], random_colour(random))

    # What it is, then the center and the size of its box as parts of the picture.
    first, last = outline.min(axis=0), outline.max(axis=0)
    box = np.concatenate([(first + last) / 2, last - first]) / SIZE
    return " ".join([str(kind), *(f"{number:.5f}" for number in box)])


def random_colour(random: np.random.Generator) -> list[int]:
    return random.integers(0, 256, size=3).tolist()
