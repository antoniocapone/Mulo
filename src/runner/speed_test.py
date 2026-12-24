"""Measures how fast this machine trains, in billions of multiplications per second.

An hour of a fast machine is worth more credit than an hour of a slow one, and
this number says how much more.
"""

import json
import os
import time

import torch
from torch import nn

DEVICE = os.environ["MULO_DEVICE"]
SECONDS = 3
IMAGES, CHANNELS, IMAGE_SIZE = 32, 64, 32

network = nn.Sequential(
    nn.Conv2d(CHANNELS, CHANNELS, kernel_size=3, padding=1),
    nn.ReLU(),
    nn.Conv2d(CHANNELS, CHANNELS, kernel_size=3, padding=1),
).to(DEVICE)
images = torch.rand(IMAGES, CHANNELS, IMAGE_SIZE, IMAGE_SIZE, device=DEVICE)

# Each of the two layers multiplies every output value 3 x 3 x CHANNELS times.
# Learning from the answer costs about twice as much as computing it.
MULTIPLICATIONS_PER_STEP = 3 * 2 * (IMAGES * CHANNELS * IMAGE_SIZE**2) * (3 * 3 * CHANNELS)


def train_one_step() -> None:
    network(images).square().mean().backward()
    if DEVICE == "cuda":
        torch.cuda.synchronize()


# The first steps are slower, because everything is being set up.
for _ in range(3):
    train_one_step()

steps = 0
started = time.perf_counter()
while time.perf_counter() - started < SECONDS:
    train_one_step()
    steps += 1
elapsed = time.perf_counter() - started

speed = steps * MULTIPLICATIONS_PER_STEP / elapsed / 1e9
with open("/out/speed.json", "w") as file:
    json.dump({"speed": speed}, file)
