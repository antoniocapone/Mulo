"""Tells ultralytics where the pictures to learn from are.

A dataset for YOLO is a folder with pictures, a text file for each that says
what can be seen in it, and a YAML file that describes the whole.
"""

from pathlib import Path

from ultralytics.data.utils import IMG_FORMATS, find_dataset_yaml
from ultralytics.utils import YAML

from shapes import draw_dataset
from work_unit import INPUTS

TEMPORARY = Path("/tmp")


def describe_dataset() -> str:
    """Returns the YAML file of the dataset that the job brings, or of a drawn one."""
    folder = INPUTS / "data"
    if not folder.exists():
        folder = TEMPORARY / "shapes"
        draw_dataset(folder)

    original = find_dataset_yaml(folder)
    # It may say where the pictures are on the machine that they come from.
    description = {**YAML.load(original), "path": str(original.parent)}
    copy = TEMPORARY / "dataset.yaml"
    YAML.save(copy, description)
    return str(copy)


def list_pictures(place: Path) -> list[Path]:
    """Returns the pictures in a folder, or those that a text file lists."""
    if place.is_file():
        return [place.parent / line for line in place.read_text().splitlines()]
    return sorted(path for path in place.rglob("*") if path.suffix[1:].lower() in IMG_FORMATS)
