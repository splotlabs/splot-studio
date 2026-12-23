# C21 sample format checks

The [worker test](../../crates/studio-engine/tests/worker/export/coverage.rs)
uses [Studio's original ramp](../../crates/studio-engine/tests/common/mod.rs).
The inputs use the project license, PolyForm Noncommercial 1.0.0.
No seed or external media is required.

```sh
cargo build --locked -p studio-engine
cargo test --locked -p studio-domain --lib c21_capabilities
cargo test --locked -p studio-engine --lib c21_capabilities
cargo test --locked -p studio-engine --test worker --test inspect --test job -- c21_capabilities an_encode_is_measured_against_its_source_at_both_depths rejected_sources invalid_reference_bytes_or_layout
```

Generate a single Y4M frame. Use the header
`YUV4MPEG2 W33 H17 F30000:1001 Ip A1:1 C<tag>\nFRAME\n` with LF line
endings. Replace `<tag>` with a value from the table. Write Y, then U and
V if present. For half-size planes round the size up. Count rows, columns
and planes from zero. At each position use
`(37*x + 11*y + 101*plane) mod 2^depth`. Write one byte at 8 bits or
one little-endian 16-bit word at 10 bits.

Use preset 10 and constant QP 0 with
[Splot v0.16.0](https://github.com/splotlabs/splot/tree/2f91fe336ddff56ea16734aae9c1445e0fd11baf).
Encode to IVF. Open the output and export raw samples without film grain.
The raw bytes must match the source planes exactly. The source must stay
unchanged. For an independent check, decode each IVF file with
`avmdec --rawvideo -o decoded.yuv input.ivf`. AVM
`f99503b6fa8041aa1fefe374bd11169e9e0910a0` produced these same raw bytes
for all eight cases.

| Tag | Raw bytes | SHA-256 of source planes and decoded output |
| --- | ---: | --- |
| mono | 561 | `7d49e3dcab79f9d82d45595076a29170c04b03cfed5f66398c0a4545e24a0dfe` |
| mono10 | 1122 | `6d0f25ec6c18b704826ee672be845cd96bc84fc383b71a5fa33b63aa053ab04f` |
| 420 | 867 | `7fbe1f9486f2593bdf78da2a5bc9263515384a0c0804d877daabe5fb81e94e28` |
| 420p10 | 1734 | `bdb603ed51f3400cb423a28f33cefb794801e3ed587fd313a203511bd16d4128` |
| 422 | 1139 | `e64745a3553b92a18f679cccaae48324a092b38c8ac67efdd22995fb9cf009d2` |
| 422p10 | 2278 | `c5d9f2efd10a3aed13bf1319d49d56bec75ccfc461f199871a5a669288dd440a` |
| 444 | 1683 | `d1ff8e429888a12b25b547365ac1af6bf948672c635bdf448986731626b23376` |
| 444p10 | 3366 | `c2b0d69a7f727d40a61784dfd105f99e5e05d2488d8c263e41cee414b14b863f` |

The [metric test](../../crates/studio-engine/tests/inspect/metrics.rs)
uses the same eight layouts at 66 × 50 for five frames with CRF 40.
Add `53*frame` before the modulus. Each plane's squared error must
match a separate sum over the actual reconstruction and original ramp.
This lossy check uses Splot for decoding. It does not use the lossless
hashes above.

Use [C20](c20-comparison/README.md) for HDR and mixed transfers.
For refusal checks, use a 12-bit Y4M header, full-range encode input,
RGB, alpha and big-endian probe descriptors, and malformed raw layouts.
Expect a specific refusal. No rejected encode can publish output.
