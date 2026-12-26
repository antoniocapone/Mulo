"""What Mulo tells a script about the work unit it is running in.

This is the whole contract between a node and a job: a few environment
variables, inputs to read from /in and results to write to /out.
"""

import os
from pathlib import Path

INPUTS = Path("/in")
RESULTS = Path("/out")

# Which unit this is, counting from zero, and how many share the work.
UNIT = int(os.environ["MULO_UNIT"])
UNITS = int(os.environ["MULO_UNITS"])

# Always zero for jobs that do not work in rounds.
ROUND = int(os.environ["MULO_ROUND"])

# The same for every unit of a job, so that they can agree on random choices.
SEED = int(os.environ["MULO_SEED"])

# Either "cpu" or "cuda".
DEVICE = os.environ["MULO_DEVICE"]
