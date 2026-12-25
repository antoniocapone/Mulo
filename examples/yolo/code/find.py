"""Finds things in new pictures with a trained YOLO network.

Units share the pictures like dealt cards: with two units, unit 0 takes pictures
0, 2, 4 and so on. That way every picture is done exactly once.
"""

import argparse
import csv
from collections.abc import Iterator
from pathlib import Path

import quiet  # Before ultralytics.
import cv2
from ultralytics.engine.results import Results

from dataset import TEMPORARY, list_pictures
from shapes import draw_pictures
from state import FILE_NAME, load_yolo
from work_unit import DEVICE, INPUTS, RESULTS, UNIT, UNITS

COLUMNS = ["picture", "name", "confidence", "left", "top", "right", "bottom"]


def find_folder() -> Path:
    """Returns the pictures that the job brings, or drawn ones that no training learns from."""
    folder = INPUTS / "pictures"
    return folder if folder.exists() else draw_pictures(TEMPORARY / "shapes", "val")


def describe(found: Results) -> Iterator[list]:
    """Tells what each thing is, how sure YOLO is of it, and where its box is, in pixels."""
    for box in found.boxes:
        edges = [round(edge, 1) for edge in box.xyxy[0].tolist()]
        yield [found.names[int(box.cls)], round(float(box.conf), 3), *edges]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previews", type=int, default=4, help="how many pictures to show")
    arguments = parser.parse_args()

    yolo = load_yolo(INPUTS / "state" / FILE_NAME)
    device = 0 if DEVICE == "cuda" else "cpu"
    folder = find_folder()
    pictures = list_pictures(folder)[UNIT::UNITS]
    rows = []
    for number, picture in enumerate(pictures):
        # Nothing comes back from a damaged picture, and ultralytics says which one it is.
        for found in yolo.predict(picture, device=device):
            rows += [[picture.relative_to(folder), *thing] for thing in describe(found)]
            if number < arguments.previews:
                cv2.imwrite(str(RESULTS / f"{picture.stem}.png"), found.plot())

    with open(RESULTS / "found.csv", "w", newline="") as file:
        csv.writer(file).writerows([COLUMNS, *rows])
    print(f"{len(pictures)} pictures: found {len(rows)} things")


if __name__ == "__main__":
    main()
