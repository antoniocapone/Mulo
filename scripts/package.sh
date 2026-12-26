#!/usr/bin/env bash
# Makes the file for whoever wants to use Mulo without building it. It holds the
# program, the guide, the examples and the recipe of the image that jobs run in.
#
#   scripts/package.sh
#
# The program only runs well on a Linux that is not older than the one where it
# was built. So the file for everybody is made on an old one, by GitHub: see
# .github/workflows/package.yml.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --locked

folder=$(mktemp --directory)
trap 'rm -r "$folder"' EXIT
mkdir "$folder/mulo"
cp target/release/mulo README.md "$folder/mulo"
# Without what the examples have left here when someone tried them.
tar --create --exclude results --exclude __pycache__ --exclude '*.pt' \
    docs examples images | tar --extract --directory "$folder/mulo"
python3 scripts/licenses.py > "$folder/mulo/LICENSES.txt"

package=target/mulo-linux-$(uname --machine).tar.gz
tar --create --gzip --owner 0 --group 0 --directory "$folder" --file "$package" mulo
echo "$package is ready"
