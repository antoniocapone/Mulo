# Train YOLO

This example trains [YOLO26](https://docs.ultralytics.com/models/yolo26) with the
`ultralytics` library, and then uses it on new pictures. It draws the pictures by
itself, with circles, squares and triangles to find, so you can try it at once:

    mulo submit examples/yolo/train.toml
    mulo submit examples/yolo/find.toml

The first time, your node gets about 70 MB of libraries. The training then takes
some minutes, even without a GPU. After every round it tells how good the network
is on pictures that it does not learn from: `mAP50` goes from 0 to 1, and should
end above 0.9. `mulo metrics` shows it for all the rounds, and the page draws it.
Then `find.toml` uses the network of the best round.

The results are in `examples/yolo/results/`. Each folder in `yolo-find` has some
pictures with what the network found in them, and a table with everything it
found, `found.csv`.

## Use your own pictures

You need a [dataset for YOLO](https://docs.ultralytics.com/datasets/detect/): a
folder with the pictures, a text file for each that says what can be seen in it,
and a YAML file that describes the whole. Write where it is in `train.toml`, in
the line that begins with `# data`, and take away the `#`. The path starts from
the folder of `train.toml`. A job can have about a hundred thousand files, so
fifty thousand pictures with their labels.

The rest of `train.toml` is made for few and very small pictures. With photos,
change this too:

| Instead of | Write |
|---|---|
| `imgsz=160` | `imgsz=640`, which is the usual size |
| `nbs=16` | nothing, unless you only have some hundreds of photos. It makes the network learn after every 16 of them, and not after 64 |
| `cpus = 2` and `memory = "2GB"` | `cpus = 4` and `memory = "8GB"` |
| `timeout = "15m"` | the time that a round may take. Without a GPU, a laptop needs about four minutes for an epoch with 1000 photos |
| `epochs=30` and `rounds = 6` | as many epochs as you want, and enough rounds for them: here each round has 5 |

You can add other
[settings of ultralytics](https://docs.ultralytics.com/usage/cfg/#train-settings)
in the same way, such as `batch=32`. With larger batches than that, also add
`workers=2`, or they will not fit in the memory that processes can share.

`find.toml` has two such lines. One says where the pictures to look at are, and
the other gives each unit only a part of them. Take away both `#`.

## Start from a trained network

A network that has already learnt from many photos needs fewer of yours. Get
one, such as `yolo26n.pt`, from the
[files that ultralytics publishes](https://github.com/ultralytics/assets/releases/tag/v8.4.0),
and put it next to `train.toml`. Then add it there to the `[inputs]`:

    network = "yolo26n.pt"

In the line that begins with `run`, replace `model=yolo26n.yaml` with
`model=/in/network/yolo26n.pt`. With the drawn shapes, one round is then enough:
`mAP50` is above 0.99 at its end, and not 0.05.

## Use more machines

Other machines take part only if their owners allow the library, from the page
or with this command:

    mulo share --allow ultralytics-opencv-headless

One machine at a time works on the training: [the one where it ends
first](../../docs/share.md#choose-where-a-job-goes), or the one that you choose.
If you send it with `--units 2`, two of them do every round together: each learns
from half of the pictures, and in the next round they swap.
[docs/manifest.md](../../docs/manifest.md#how-to-split-it) says when this pays.

## Go on with it

To train longer, write larger numbers for both `epochs` and `rounds`, and then
use `mulo resume`.

To use the network outside of Mulo, turn it into a `.pt` file like those of
ultralytics. On a computer with that library, run this in `examples/yolo/code`:

    python -c "from state import load_yolo; load_yolo('../results/yolo-train/best/state.safetensors').save('../trained.pt')"

These scripts come [without conditions](../LICENSE), but the library does not. If
you build something with ultralytics, look at
[its license](https://www.ultralytics.com/license) first: it is AGPL-3.0, unless
you pay for another one.
