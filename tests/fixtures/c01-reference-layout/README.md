# C01 reference layout vector

Run `python3 generate.py` from this directory to create the raw-plane files and `manifest.json`.
The recipe uses four 64×48 outputs at 24/1 fps. It covers 8-bit and 10-bit 4:2:0 samples.

Each frame stores Y, then U, then V. Chroma uses one half of the luma width and height.
The 10-bit stream stores each sample in a little-endian 16-bit word.
The expected samples come from the formula in the manifest, not from an AV2 decoder.

The big-endian payload and one-byte-short file support invalid-input checks.

The scan cases include equal inputs, early and late mismatches, a negative delta, an unmatched tail, incompatible display domains, and same-name source replacement.

The 8-bit and 10-bit canonical cases expect the first mismatch at output 2, Y(17,9). The expected B minus A value is 1.
