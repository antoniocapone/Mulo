"""Saves and restores a YOLO training in progress.

The file holds what the next round needs to go on: the network, what the
optimizer remembers of past steps, and how many of them there have been.
ultralytics itself would write a .pt file, which Mulo refuses because it can
carry programs.
"""

import json
from pathlib import Path

import torch
from safetensors.torch import load_file, save_file
from ultralytics import YOLO
from ultralytics.models.yolo.detect import DetectionTrainer
from ultralytics.nn.tasks import DetectionModel
from ultralytics.utils import YAML

FILE_NAME = "state.safetensors"


def save_state(path: Path, trainer: DetectionTrainer, planned_steps: float) -> None:
    # The average of the last networks. YOLO trusts it more than the last one.
    network = trainer.ema.ema
    tensors = {f"network.{name}": tensor for name, tensor in network.state_dict().items()}
    for parameter, memory in trainer.optimizer.state_dict()["state"].items():
        for name, tensor in memory.items():
            tensors[f"optimizer.{parameter}.{name}"] = tensor
    tensors["steps"] = torch.tensor(trainer.ema.updates)

    # Whoever uses the network must know how it is made, and what it finds.
    description = {
        "layers": network.yaml,
        "head_width": network.model[-1].cv3[0][-1].in_channels,
        "names": network.names,
        "size": trainer.args.imgsz,
        "planned_steps": planned_steps,
    }
    letters = json.dumps(description).encode()
    tensors["description"] = torch.tensor(list(letters), dtype=torch.uint8)

    # On a GPU, ultralytics keeps weights in an order that cannot be saved.
    save_file({name: tensor.contiguous() for name, tensor in tensors.items()}, path)


def load_description(path: Path) -> dict:
    return json.loads(bytes(load_file(path)["description"].tolist()))


def load_weights(path: Path) -> dict[str, torch.Tensor]:
    return {
        name.removeprefix("network."): tensor
        for name, tensor in load_file(path).items()
        if name.startswith("network.")
    }


def load_optimizer(path: Path) -> tuple[dict[int, dict[str, torch.Tensor]], int]:
    """Returns what the optimizer remembers, and how many steps it has done."""
    memory: dict[int, dict[str, torch.Tensor]] = {}
    tensors = load_file(path)
    for full_name, tensor in tensors.items():
        if full_name.startswith("optimizer."):
            _, parameter, name = full_name.split(".")
            memory.setdefault(int(parameter), {})[name] = tensor
    return memory, int(tensors["steps"])


def load_yolo(path: Path) -> YOLO:
    """Returns the network, ready to use, as if ultralytics had read a .pt file."""
    description = load_description(path)
    # The name of this file, such as yolo26n.yaml, says how large the network is.
    layers = Path("/tmp") / Path(description["layers"]["yaml_file"]).name
    YAML.save(layers, description["layers"])

    yolo = YOLO(layers)
    # A training that starts from a .pt file keeps the head as wide as it was there.
    # The layers do not say so, but `load` widens the head to be like another one.
    wide = {**description["layers"], "nc": description["head_width"]}
    yolo.model.load(DetectionModel(wide, verbose=False), verbose=False)
    yolo.model.load_state_dict(load_weights(path))
    yolo.model.names = {int(number): name for number, name in description["names"].items()}
    # The size of the pictures, for now and for the .pt file that `save` may write.
    yolo.overrides["imgsz"] = description["size"]
    yolo.ckpt["train_args"] = {"imgsz": description["size"]}
    return yolo
