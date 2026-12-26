"""Draws the pictures the U-Net learns from.

Each picture holds a few ellipses, crossed by thin bars, on a noisy background.
The mask marks the ellipses only. Bars are as bright as ellipses, so the
network has to recognise shapes and not just brightness.
"""

import numpy as np

from work_unit import RESULTS, SEED

IMAGE_SIZE = 64
PICTURES = {"train": 2048, "test": 256}
# A single file for all of them could not be divided among units.
FILES = 16


def random_distances(random: np.random.Generator, half_height: float, half_width: float):
    """Places a shape at random, turned by a random angle.

    Returns how far each pixel is from its center along its height and its
    width, where 1 is the edge of the shape.
    """
    rows, columns = np.mgrid[0:IMAGE_SIZE, 0:IMAGE_SIZE]
    center_row, center_column = random.uniform(0, IMAGE_SIZE, size=2)
    angle = random.uniform(0, np.pi)

    down, right = rows - center_row, columns - center_column
    along_height = down * np.cos(angle) + right * np.sin(angle)
    along_width = right * np.cos(angle) - down * np.sin(angle)
    return along_height / half_height, along_width / half_width


def random_ellipse(random: np.random.Generator) -> np.ndarray:
    along_height, along_width = random_distances(random, *random.uniform(6, 14, size=2))
    return along_height**2 + along_width**2 <= 1


def random_bar(random: np.random.Generator) -> np.ndarray:
    along_height, along_width = random_distances(random, random.uniform(1, 2), 30)
    return np.maximum(abs(along_height), abs(along_width)) <= 1


def draw_picture(random: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    image = np.full((IMAGE_SIZE, IMAGE_SIZE), random.uniform(0, 80))
    mask = np.zeros((IMAGE_SIZE, IMAGE_SIZE), dtype=np.uint8)

    for _ in range(random.integers(1, 5)):
        ellipse = random_ellipse(random)
        image[ellipse] = random.uniform(120, 255)
        mask[ellipse] = 1
    for _ in range(random.integers(1, 5)):
        bar = random_bar(random)
        image[bar] = random.uniform(120, 255)
        mask[bar] = 0

    image += random.normal(0, 25, size=image.shape)
    return image.clip(0, 255).astype(np.uint8), mask


def main() -> None:
    random = np.random.default_rng(SEED)
    for name, count in PICTURES.items():
        folder = RESULTS / name
        folder.mkdir()
        for number in range(FILES):
            images, masks = zip(*(draw_picture(random) for _ in range(count // FILES)))
            np.save(folder / f"{number:02}.images.npy", np.stack(images))
            np.save(folder / f"{number:02}.masks.npy", np.stack(masks))
        print(f"drew {count} pictures for {name}")


if __name__ == "__main__":
    main()
