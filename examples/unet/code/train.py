"""Trains the U-Net for some steps and saves a checkpoint.

A long training is a chain of rounds. Each round continues from the checkpoint
of the one before, which Mulo puts in /in/state. When several units share a
round, each trains on different pictures and Mulo averages their checkpoints.
"""

import argparse
import json

import numpy as np
import torch
from torch.nn import functional

import checkpoint
import work_unit
from pictures import evaluate, load_pictures
from unet import UNet


def read_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--steps", type=int, default=200)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument(
        "--learning-rates",
        type=float,
        nargs="+",
        default=[0.01],
        help="give several to compare them: each unit tries one",
    )
    return parser.parse_args()


def train(model, optimizer, images, masks, steps: int, batch_size: int) -> None:
    # Units must not repeat each other's work, nor that of earlier rounds.
    choose = np.random.default_rng([work_unit.SEED, work_unit.ROUND, work_unit.UNIT])
    for step in range(1, steps + 1):
        batch = choose.integers(len(images), size=batch_size)
        loss = functional.binary_cross_entropy_with_logits(model(images[batch]), masks[batch])
        optimizer.zero_grad()
        loss.backward()
        optimizer.step()
        if step % 50 == 0:
            print(f"step {step}: loss {loss.item():.4f}")


def main() -> None:
    arguments = read_arguments()
    learning_rate = arguments.learning_rates[work_unit.UNIT % len(arguments.learning_rates)]

    # A result can only be checked by repeating it, so repeating must be exact.
    torch.use_deterministic_algorithms(True)

    # Units that share a round must begin with the same weights, or averaging
    # what they learned would make no sense.
    torch.manual_seed(work_unit.SEED)
    model = UNet().to(work_unit.DEVICE)
    optimizer = torch.optim.Adam(model.parameters(), lr=learning_rate)

    previous_round = work_unit.INPUTS / "state" / checkpoint.FILE_NAME
    if previous_round.exists():
        checkpoint.load_checkpoint(previous_round, model, optimizer)

    images, masks = load_pictures("train")
    train(model, optimizer, images, masks, arguments.steps, arguments.batch_size)
    checkpoint.save_checkpoint(work_unit.RESULTS / checkpoint.FILE_NAME, model, optimizer)

    metrics = {"learning_rate": learning_rate, **evaluate(model, *load_pictures("test"))}
    (work_unit.RESULTS / "metrics.json").write_text(json.dumps(metrics))
    print(f"unseen pictures: loss {metrics['loss']:.4f}, overlap {metrics['overlap']:.3f}")


if __name__ == "__main__":
    main()
