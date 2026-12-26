"""Trains a network for some steps, and saves it for the next round.

As it is, the network learns to tell two spirals apart. The first part of this
file is yours: put your own network, data and training there. The second part
is what Mulo needs. It suits most networks, so you may never have to touch it.
"""

import argparse
import json

import numpy as np
import torch
from torch.nn import functional

import checkpoint
import work_unit

# ---- Yours ----


def make_network() -> torch.nn.Module:
    return torch.nn.Sequential(
        torch.nn.Linear(2, 64),
        torch.nn.Tanh(),
        torch.nn.Linear(64, 64),
        torch.nn.Tanh(),
        torch.nn.Linear(64, 1),
    )


def make_optimizer(network: torch.nn.Module) -> torch.optim.Optimizer:
    return torch.optim.Adam(network.parameters(), lr=0.003)


def load_data(part: str) -> tuple[torch.Tensor, torch.Tensor]:
    """Points near two spirals, and which of the two each belongs to.

    These are invented here. To read yours, name their folder in the manifest,
    under [inputs]. Then it appears as work_unit.INPUTS / "data".
    """
    choose = np.random.default_rng([work_unit.SEED, {"train": 0, "test": 1}[part]])
    spiral = choose.integers(2, size=2000)
    distance = choose.uniform(0.1, 1, size=2000)
    angle = 3 * np.pi * distance + np.pi * spiral
    points = np.stack([distance * np.cos(angle), distance * np.sin(angle)], axis=1)
    points += choose.normal(scale=0.03, size=points.shape)

    def to_tensor(array: np.ndarray) -> torch.Tensor:
        return torch.tensor(array, dtype=torch.float32, device=work_unit.DEVICE)

    return to_tensor(points), to_tensor(spiral)


def train(network: torch.nn.Module, optimizer: torch.optim.Optimizer, steps: int) -> None:
    points, spiral = load_data("train")
    # Units must not repeat each other's work, nor that of earlier rounds.
    choose = np.random.default_rng([work_unit.SEED, work_unit.ROUND, work_unit.UNIT])
    network.train()
    for _ in range(steps):
        batch = choose.integers(len(points), size=64)
        answers = network(points[batch]).squeeze(1)
        loss = functional.binary_cross_entropy_with_logits(answers, spiral[batch])
        optimizer.zero_grad()
        loss.backward()
        optimizer.step()


def measure(network: torch.nn.Module) -> dict[str, float]:
    """How good the network is, on data that it does not learn from."""
    points, spiral = load_data("test")
    network.eval()
    with torch.no_grad():
        answers = network(points).squeeze(1)
    loss = functional.binary_cross_entropy_with_logits(answers, spiral)
    accuracy = ((answers > 0) == (spiral == 1)).float().mean()
    return {"loss": loss.item(), "accuracy": accuracy.item()}


# ---- What Mulo needs ----


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--steps", type=int, default=200)
    arguments = parser.parse_args()

    # The same unit must always give the same result. If two machines disagree,
    # Mulo takes one of them for faulty.
    torch.use_deterministic_algorithms(True)
    torch.manual_seed(work_unit.SEED)
    network = make_network().to(work_unit.DEVICE)
    optimizer = make_optimizer(network)

    # The first round finds nothing here, and starts from the beginning.
    previous_round = work_unit.INPUTS / "state" / checkpoint.FILE_NAME
    if previous_round.exists():
        checkpoint.load_checkpoint(previous_round, network, optimizer)

    train(network, optimizer, arguments.steps)
    checkpoint.save_checkpoint(work_unit.RESULTS / checkpoint.FILE_NAME, network, optimizer)

    # "mulo metrics" and the page show these numbers for every round.
    metrics = measure(network)
    (work_unit.RESULTS / "metrics.json").write_text(json.dumps(metrics))
    print(", ".join(f"{name} {value:.4f}" for name, value in metrics.items()))


if __name__ == "__main__":
    main()
