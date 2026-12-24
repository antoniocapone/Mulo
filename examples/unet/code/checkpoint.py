"""Saves and restores a training in progress.

The file holds the network's weights and the optimizer's memory of past steps.
Without the latter, every round would start as if the training had just begun.
"""

from pathlib import Path

import torch
from safetensors.torch import load_file, save_file

FILE_NAME = "checkpoint.safetensors"


def save_checkpoint(path: Path, model: torch.nn.Module, optimizer: torch.optim.Optimizer) -> None:
    tensors = {f"model.{name}": tensor for name, tensor in model.state_dict().items()}
    for parameter, memory in optimizer.state_dict()["state"].items():
        for name, tensor in memory.items():
            tensors[f"optimizer.{parameter}.{name}"] = tensor
    save_file(tensors, path)


def load_checkpoint(
    path: Path, model: torch.nn.Module, optimizer: torch.optim.Optimizer | None = None
) -> None:
    """Restores the model and, to continue training, the optimizer too."""
    weights, optimizer_memory = {}, {}
    for full_name, tensor in load_file(path).items():
        owner, name = full_name.split(".", maxsplit=1)
        if owner == "model":
            weights[name] = tensor
        else:
            parameter, memory_name = name.split(".")
            optimizer_memory.setdefault(int(parameter), {})[memory_name] = tensor

    model.load_state_dict(weights)
    if optimizer is not None:
        settings = optimizer.state_dict()["param_groups"]
        optimizer.load_state_dict({"state": optimizer_memory, "param_groups": settings})
