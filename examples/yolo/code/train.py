"""Trains a YOLO network for one round, which is a part of a longer training.

A long training is a chain of rounds. Each round continues from the state of the
one before, which Mulo puts in /in/state. When several units share a round, each
learns from other pictures and Mulo averages the networks they arrive at.
"""

import argparse
import json
import sys
from pathlib import Path

import quiet  # Before ultralytics.
import numpy as np
import torch
from ultralytics.cfg import parse_key_value_pair
from ultralytics.models.yolo.detect import DetectionTrainer
from ultralytics.nn.tasks import DetectionModel

from dataset import TEMPORARY, describe_dataset, list_pictures
from state import FILE_NAME, load_description, load_optimizer, load_weights, save_state
from work_unit import DEVICE, INPUTS, RESULTS, ROUND, SEED, UNIT, UNITS

LAST_STATE = INPUTS / "state" / FILE_NAME
# The usual measures of ultralytics. The second is stricter about where things are.
QUALITY = ["mAP50", "mAP50-95"]


class RoundTrainer(DetectionTrainer):
    """Does what ultralytics does, but only for the epochs of one round."""

    def __init__(self, epochs_per_round: int, settings: dict) -> None:
        super().__init__(overrides=settings)
        self.first_epoch = ROUND * epochs_per_round
        self.last_epoch = self.first_epoch + epochs_per_round - 1

    def get_dataset(self) -> dict:
        """Units share the pictures like dealt cards, and swap them at every round."""
        dataset = super().get_dataset()
        places = dataset["train"] if isinstance(dataset["train"], list) else [dataset["train"]]
        pictures = [str(picture) for place in places for picture in list_pictures(Path(place))]
        ours = TEMPORARY / "pictures_of_this_unit.txt"
        ours.write_text("\n".join(pictures[(UNIT + ROUND) % UNITS :: UNITS]))
        return {**dataset, "train": str(ours)}

    def get_model(self, *arguments, **settings) -> DetectionModel:
        # Units that share a round must begin with the same network, or averaging
        # what they learned would make no sense.
        with torch.random.fork_rng():
            torch.manual_seed(SEED)
            network = super().get_model(*arguments, **settings)
        if LAST_STATE.exists():
            network.load_state_dict(load_weights(LAST_STATE))
        return network

    def build_optimizer(self, *arguments, iterations: float, **settings) -> torch.optim.Optimizer:
        """Keeps the kind of optimizer that the training began with.

        ultralytics chooses it by the number of steps, which grows if someone makes
        the training longer. Another kind could not use what this one remembers.
        """
        self.planned_steps = iterations
        if ROUND > 0:
            self.planned_steps = load_description(LAST_STATE)["planned_steps"]
        return super().build_optimizer(*arguments, iterations=self.planned_steps, **settings)

    def resume_training(self, _checkpoint: dict | None) -> None:
        """Goes on from the last round as ultralytics does from a .pt file."""
        if ROUND == 0:
            return
        memory, steps = load_optimizer(LAST_STATE)
        self.resume = True
        super().resume_training(
            {
                "epoch": self.first_epoch - 1,
                "ema": self.model,
                "updates": steps,
                "optimizer": {**self.optimizer.state_dict(), "state": memory},
            }
        )

    def save_model(self) -> None:
        """Does nothing: what we keep is saved when the round is over."""


def stop_after_the_round(trainer: RoundTrainer) -> None:
    trainer.stop = trainer.epoch >= trainer.last_epoch


def tell(trainer: RoundTrainer) -> None:
    losses = ", ".join(f"{name} {float(loss):.3f}" for name, loss in trainer.tloss.items())
    print(f"epoch {trainer.epoch + 1} of {trainer.epochs}: {losses}")


def read_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--epochs-per-round", type=int, required=True)
    parser.add_argument(
        "settings",
        type=parse_key_value_pair,
        nargs="*",
        help="what ultralytics can be told about a training, such as epochs=30",
    )
    return parser.parse_args()


def main() -> None:
    arguments = read_arguments()
    settings = {
        "data": describe_dataset(),
        "device": 0 if DEVICE == "cuda" else "cpu",
        # Units must not repeat each other's work, nor that of earlier rounds.
        "seed": int(np.random.default_rng([SEED, ROUND, UNIT]).integers(2**31)),
        # More processes would not fit in the memory that they may share, which is 1 GB.
        "workers": 4,
        "project": str(TEMPORARY),
        "plots": False,
        # Once at the end of the round is enough.
        "val": False,
        **dict(arguments.settings),
    }

    trainer = RoundTrainer(arguments.epochs_per_round, settings)
    if trainer.first_epoch >= trainer.epochs:
        sys.exit(f"all {trainer.epochs} epochs are done: to go on, make `epochs` larger too")
    trainer.add_callback("on_train_epoch_end", stop_after_the_round)
    trainer.add_callback("on_fit_epoch_end", tell)
    trainer.train()
    save_state(RESULTS / FILE_NAME, trainer, trainer.planned_steps)

    # From 0 to 1: how well it finds things in pictures that it does not learn from.
    quality = {name: round(trainer.metrics[f"metrics/{name}(B)"], 4) for name in QUALITY}
    metrics = {"epochs": trainer.epoch + 1, **quality}
    (RESULTS / "metrics.json").write_text(json.dumps(metrics))
    print("other pictures: " + ", ".join(f"{name} {value:.3f}" for name, value in quality.items()))


if __name__ == "__main__":
    main()
