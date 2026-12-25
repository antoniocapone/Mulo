"""Keeps ultralytics from saying more than what is wrong.

It would write a page for every epoch, and starts talking as soon as it is
imported. So this must be imported before it.
"""

import logging
import os

# This also hides the progress bars.
os.environ["YOLO_VERBOSE"] = "False"

from ultralytics.utils import LOGGER


def is_worth_saying(record: logging.LogRecord) -> bool:
    message = record.getMessage()
    # It only mentions the pictures and labels that it leaves out, but gives a
    # warning if it cannot write next to them, as nobody can in /in.
    if "corrupt" in message:
        return True
    return record.levelno >= logging.WARNING and "cache not saved" not in message


LOGGER.addFilter(is_worth_saying)
for speaker in [LOGGER, *LOGGER.handlers]:
    speaker.setLevel(logging.INFO)
