# Check the HDR display path

Studio has **no qualified HDR output**. Use Analyze for native sample values
and HDR declarations. An HDR display can show the same 8-bit diagnostic
picture as an SDR display. A bright picture or a screenshot cannot establish
the luminance of the panel.

## Run the developer probe

Run these commands from the repository root on a desktop.

```sh
cargo run --locked -p studio-app --example display_probe
cargo run --locked -p studio-app --example display_probe -- --software
cargo run --locked -p studio-app --example display_probe -- --watch
cargo test --locked -p studio-app --example display_probe
cargo test --locked -p studio-app --example display_probe -- --ignored
```

The [probe](../crates/studio-app/examples/display_probe/main.rs) opens
Studio's Slint notice window without opening a project or starting a worker.
Read the results in the terminal. The window closes after one sample.
With `--watch`, move the window to another display or change the display
mode. The probe reads the current monitor once per second for 60 samples.
Press Escape to stop early. Changes between samples can go undetected.

- **Display.** On macOS, the probe matches the window's monitor to the
  [AppKit screen number](https://developer.apple.com/documentation/appkit/nsscreen/devicedescription).
  [Extended dynamic range (EDR)](https://developer.apple.com/documentation/metal/determining-support-for-edr-values)
  is supported when the potential maximum exceeds 1×. A potential of 1×
  means unsupported. A [current limit](https://developer.apple.com/documentation/appkit/nsscreen/maximumextendeddynamicrangecolorcomponentvalue)
  of 1× can occur on a capable screen. The
  [reference limit](https://developer.apple.com/documentation/appkit/nsscreen/maximumreferenceextendeddynamicrangecolorcomponentvalue)
  can be unavailable. These are component ratios. Do not convert them to
  cd/m² without a measured white level. A missing screen, inconsistent limits
  or a platform without a display query gives **unknown**.
- **Linux.** Each sample checks the
  [Slint window handle](https://docs.slint.dev/latest/docs/rust/slint/struct.WindowHandle).
  Read the connection in the terminal. An X11 client on a Wayland desktop
  reports X11. A missing or unrecognized handle gives an unknown connection.
  On [Wayland](https://wayland.app/protocols/color-management-v1), Studio
  does not request color feedback or set an HDR image description for this
  surface. On X11, Studio cannot verify the output color space. Both paths
  report **Compositor HDR unknown** and use the diagnostic picture.
  Repeat with `--software --watch` to check the same monitor changes without
  GPU import. To test another connection, restart the probe in that session.
- **Renderer.** At each wgpu setup the probe imports a one-pixel 8-bit texture
  and a half-float texture on the window's device. The result describes only
  [Slint image import](https://docs.slint.dev/latest/docs/rust/slint/wgpu_30/enum.TextureImportError).
  The software path has no GPU import. Before setup and after teardown,
  the result is unknown. A texture creation error gives unknown for that
  format. Each sample polls the device without waiting, even when the
  window is idle. Both results are unknown while the queue is busy.
  A failed poll or device loss invalidates both until the next setup.
  The last command needs a GPU adapter. It checks validation recovery
  and destroys test devices before and after the probe. It does not
  reset the driver. A sleeping display can still report screen limits.
  Device support alone cannot qualify the compositor.
- **Studio.** The [playback shader](../crates/studio-app/src/controller/playback.wgsl)
  writes RGBA8. The [CPU transform](../crates/studio-engine/src/picture.rs)
  rounds the presentation copy to 8 bits. Both paths remain diagnostic.
  Slint 1.19.1 rejects `Rgba16Float` as an image. Converting that texture
  to the current 8-bit format would lose the required range.

## Which values can I use?

| Domain | Meaning |
| --- | --- |
| Native samples | Keep the original depth, plane, visible coordinates, range, chroma position, layer, output and film grain policy. Scopes counts these codes even if display interpretation is unavailable. |
| Diagnostic picture | An 8-bit approximation. It can clip. Never use a displayed pixel to recover the source code or absolute luminance. |
| SDR tone mapping | Unavailable. A future mapping must be an explicit choice with a recorded operator, source assumptions, target white and peak. |
| HDR presentation | Unavailable. The approved design keeps a dedicated video surface inside the existing viewer. Slint retains the controls, focus and overlays. |

Splot supplies the color description and effective HDR declarations for each
output. Keep missing, unresolved and out-of-scope declarations distinct.
Mastering metadata, MaxCLL and MaxFALL describe the stream. They cannot set
the measured panel peak or replace the measured sample distribution.

For the reference transform, require BT.2020 primaries, the non-constant
luminance matrix (both code 9), explicit range, and PQ (16) or HLG (18).
Stop the transform if these fields are missing or incompatible. Preserve
native readout. Do not infer the transfer from bit depth. Display selection
does not change comparisons, metric eligibility or Encode admission.

## Compare native samples

In **Compare**, open both files of a [C20 pair](../tests/fixtures/c20-comparison/README.md).
Select **Y plane** or **Difference**. Read the values with **Read Sample**.
The badge identifies the diagnostic picture. A display gain changes only
the difference image. Studio calculates B − A before it rounds the image
to 8 bits. Both PQ samples at (31, 31) display as 16. The native codes
are 64 and 65.

The measurement policy in the app and the JSON and CSV reports applies
to visible native codes. MSE and PSNR use the native error. SSIM and
MS-SSIM describe structure in these codes. The structural reports record
the declared sample domains and the calculation. These scores cannot
establish HDR viewing quality. Studio refuses the SDR VMAF models for PQ
and HLG. Different declared transfers prevent native subtraction, even
when the samples match.

| Platform | Diagnostic evidence | Physical HDR output |
| --- | --- | --- |
| macOS, Apple silicon | [Built-in display and Metal probe](https://github.com/splotlabs/splot-studio/pull/517), [software viewer](https://github.com/splotlabs/splot-studio/actions/runs/51228921769/job/158237137551). Current headroom varied. Reference mode was unavailable. | Off. External screens, mixed displays and panel luminance are unverified. |
| Linux, x86-64 | [Software viewer](https://github.com/splotlabs/splot-studio/actions/runs/51228921769/job/158237137944). The [connection probe](https://github.com/splotlabs/splot-studio/pull/528) distinguishes Wayland and X11. | Off. [Desktop verification](https://github.com/splotlabs/splot-studio/issues/516) is pending. |
| Windows | The [automated regression suite](https://github.com/splotlabs/splot-studio/actions/runs/51228921769/job/158237137965) ran. Physical testing is deferred. | Off. No qualified display path. |

A monitor move or renderer restart cannot enable HDR. The viewer has no
qualified surface to retain. The developer probe samples the display again.
The source identities, alignment and sample domains determine the native
comparison. No monitor measurement enters the result.

## Numerical reference

The [test equations](../crates/studio-app/examples/display_probe/signal.rs)
use [BT.2100-3](https://www.itu.int/dms_pubrec/itu-r/rec/bt/R-REC-BT.2100-3-202502-I%21%21PDF-E.pdf)
with a D65 white point. PQ represents absolute display light up to
10,000 cd/m². HLG uses a reference peak of 1,000 cd/m², black at zero and
system gamma 1.2. The gain for all three HLG components depends on scene
luminance. The nominal HDR reference white is 203 cd/m²
([BT.2408-8](https://www.itu.int/dms_pub/itu-r/opb/rep/R-REP-BT.2408-8-2024-PDF-E.pdf)).
These test conditions make no assumption about the connected panel.

The [c20-display-contract vector](../tests/fixtures/c20-display-contract.json)
contains two 10-bit 4:4:4 rows. Each entry gives the Y, Cb and Cr codes,
then the expected linear R, G and B components in cd/m² for PQ and HLG.
The limited row has 17 samples and the full row has seven. For example,
limited Y 721 with neutral chroma gives about 983.378 cd/m² in PQ and
203.152 cd/m² in HLG. Adjacent black steps must remain distinct.

To reproduce the original Studio vector, use the listed neutral steps
with chroma 512. Add three patches. Set each primary in turn to 0.96 and
the other two to 0.04 in nonlinear RGB. Apply the BT.2020 matrix and round
each code to the nearest integer. For limited range use luma 64–940 and
chroma 64–960. For full range use a scale of 1,023 and chroma center 512.
Use these SHA-256 values to check the tightly packed planar Y, Cb and Cr
data in little-endian 16-bit words.

- `54428eb0bc982a67759587caeffa85238fb2fe5022f75eacf69b45bc4f86924d` for limited range
- `b8c9243ecbd42d7b6161cb7de4d84754dc537ccca5605e5d6119dceaa8114fff` for full range

The independent calculation used Python 3.15.3 Decimal with 44 digits. It used
no random seed. Invert the matrix on the quantized codes. For each nonlinear
component, use 120 bisections of the forward PQ function on [0, 10000]
or the HLG camera function on [0, 2]. Set black to zero. For HLG, apply
the reference output transform to the recovered scene triplet. Use
`a = 0.17883277` and derive the other two curve constants from it.
This rounded constant gives about 1,000.000032 cd/m² at the nominal peak.
Round the results to ten decimal places. The test uses an absolute
tolerance of 0.00000001 cd/m² for arithmetic only.

## Qualify a future output surface

The [display decision](https://github.com/splotlabs/splot-studio/issues/338)
covers the probe and contract only. The macOS development build uses
`objc2`, `objc2-foundation` and AppKit for the screen query. The probe adds
no production dependency, unsafe block or HDR surface. Each platform needs
approval and physical evidence before activation.

1. Record the Studio build and codec revision, OS, compositor, GPU, driver,
   display model, connection, display mode, scale, brightness, ambient
   conditions, instrument and calibration. Bind the measurement to the
   actual window and device. Keep unknown fields explicit.
2. On [Windows](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/high-dynamic-range),
   verify the active output, current DXGI factory, swap chain format and
   color space. On [macOS](https://developer.apple.com/documentation/metal/performing-your-own-tone-mapping),
   verify the Metal layer, extended color space and current EDR limits.
   On [Wayland](https://wayland.app/protocols/color-management-v1), check
   the compositor's image descriptions and feedback for the actual surface.
   Treat an unverified path as unknown.
3. Display the patches at a fixed size and surround. Measure black, the
   near-black ramp, white, peak and primary chromaticities with a calibrated
   instrument. Record patch area, dwell time, expected and measured values,
   uncertainty, clipping and any system mapping. Check the overlays at
   different zoom levels and window sizes.
4. Repeat with HDR off, on an SDR screen and across mixed displays.
   Move the window, disconnect a display, sleep and wake the system, change
   the profile or compositor and recreate the device. Invalidate the output
   decision on each change. Require fresh evidence before HDR resumes.
   For an unsupported or unknown path, label the diagnostic fallback and
   keep the original sample values and scope checksums.
