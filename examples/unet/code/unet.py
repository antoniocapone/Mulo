"""A small U-Net that finds the ellipses in a grey image."""

import torch
from torch import nn


def two_convolutions(channels_in: int, channels_out: int) -> nn.Sequential:
    return nn.Sequential(
        nn.Conv2d(channels_in, channels_out, kernel_size=3, padding=1),
        nn.GroupNorm(num_groups=4, num_channels=channels_out),
        nn.ReLU(),
        nn.Conv2d(channels_out, channels_out, kernel_size=3, padding=1),
        nn.GroupNorm(num_groups=4, num_channels=channels_out),
        nn.ReLU(),
    )


class UNet(nn.Module):
    """Shrinks the image to understand whole shapes, then grows it back.

    Shrinking loses fine detail. To recover it, every step on the way up also
    receives the features saved at the same size on the way down.
    """

    def __init__(self, channels: int = 8):
        super().__init__()
        self.shrink = nn.MaxPool2d(kernel_size=2)

        self.down_1 = two_convolutions(1, channels)
        self.down_2 = two_convolutions(channels, channels * 2)
        self.down_3 = two_convolutions(channels * 2, channels * 4)
        self.bottom = two_convolutions(channels * 4, channels * 8)

        self.grow_3 = nn.ConvTranspose2d(channels * 8, channels * 4, kernel_size=2, stride=2)
        self.up_3 = two_convolutions(channels * 8, channels * 4)
        self.grow_2 = nn.ConvTranspose2d(channels * 4, channels * 2, kernel_size=2, stride=2)
        self.up_2 = two_convolutions(channels * 4, channels * 2)
        self.grow_1 = nn.ConvTranspose2d(channels * 2, channels, kernel_size=2, stride=2)
        self.up_1 = two_convolutions(channels * 2, channels)

        self.score = nn.Conv2d(channels, 1, kernel_size=1)

    def forward(self, images: torch.Tensor) -> torch.Tensor:
        """Returns one score per pixel: above zero means "ellipse"."""
        full = self.down_1(images)
        half = self.down_2(self.shrink(full))
        quarter = self.down_3(self.shrink(half))
        eighth = self.bottom(self.shrink(quarter))

        quarter = self.up_3(torch.cat([self.grow_3(eighth), quarter], dim=1))
        half = self.up_2(torch.cat([self.grow_2(quarter), half], dim=1))
        full = self.up_1(torch.cat([self.grow_1(half), full], dim=1))
        return self.score(full)
