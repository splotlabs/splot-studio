# C01 reference layout vector

Run `python3 generate.py` from this directory to create the raw-plane files and `manifest.json`.
The recipe uses four 64×48 outputs at 24/1 fps. It covers 8-bit and 10-bit 4:2:0 samples.

Each frame stores Y, then U, then V. Chroma uses one half of the luma width and height.
The 10-bit stream stores each sample in a little-endian 16-bit word.
The expected samples come from the formula in the manifest, not from an AV2 decoder.

The big-endian payload, one-byte-short file, and same-name replacement pair support invalid-input checks.
