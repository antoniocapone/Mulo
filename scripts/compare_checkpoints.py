"""Prints the table for compare-machines.sh.

The distance between two results is measured against how much the training
changed the weights: 0 means identical, 1 means as different as if one of the
two had not trained at all.
"""

import json
from pathlib import Path

import numpy as np
from safetensors.numpy import load_file


def weights(folder: Path) -> np.ndarray:
    tensors = load_file(folder / "checkpoint.safetensors")
    names = sorted(name for name in tensors if name.startswith("model."))
    return np.concatenate([tensors[name].ravel() for name in names])


def overlap(folder: Path) -> float:
    return json.loads((folder / "metrics.json").read_text())["overlap"]


start = weights(Path("/in/0/start"))
print("steps   distance   overlap A   overlap B")
for steps in (1, 10, 100):
    folder_a, folder_b = Path(f"/in/{steps}/a"), Path(f"/in/{steps}/b")
    change = np.linalg.norm(weights(folder_a) - start)
    distance = np.linalg.norm(weights(folder_b) - weights(folder_a)) / change
    print(f"{steps:5}   {distance:8.6f}   {overlap(folder_a):9.3f}   {overlap(folder_b):9.3f}")
