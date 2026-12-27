# Camera Tracking and Spline Masks

This document specifies 2D feature point detection and tracking, camera motion solving (Structure from Motion), camera curve application to sequences, keyframable cubic Bezier spline masks, and the `spline_mask` compositor node implemented in `formora-core` and `formora-media`.

Implementation lives in:

- `crates/formora-core/src/tracking_mask.rs` — scene document types (`TrackingClipDoc`, `Track2D`, `CameraSolution`, `SplineMaskDoc`, `MaskSpline`, `MaskVertex`), validation, and bounds.
- `crates/formora-core/src/composite.rs` — `spline_mask` node specification and validation.
- `crates/formora-media/src/tracking/` — Shi-Tomasi detection, pyramidal Lucas-Kanade optical flow with ZNCC confidence, Hartley 8-point Essential matrix + DLT triangulation + RANSAC PnP + Levenberg-Marquardt Bundle Adjustment (`nalgebra` + `libm`), and registered `tracking.*` operations.
- `crates/formora-media/src/mask/` — adaptive cubic Bezier flattening, scanline supersampled rasterization, feathering, PNG output, and registered `mask.*` operations.
- `crates/formora-media/src/composite/mod.rs` — `spline_mask` runtime evaluation.

## Units, Axes, and Camera Convention

- **World frame:** right-handed, Z up, units in metres (after scale alignment via `tracking.apply`).
- **Camera local frame:** matches `docs/sequence.md` and `formora-render`:
  - `+X` right (image `+u` left-to-right)
  - `+Y` up (image `-v` bottom-to-top, so pixel `+v` points downward)
  - `-Z` forward (optical axis into the scene; visible points have `p_cam.z < 0`, depth `d = -p_cam.z > 0`)
- **Pinhole intrinsics:**
  - `fx = fy = (focal_length_mm / sensor_width_mm) * width_px`
  - `cx = width_px * 0.5`
  - `cy = height_px * 0.5`
  - Vertical field of view: `fov_y_radians = 2 * atan2(height_px * 0.5, fy)`
- **Projection with optional single radial distortion coefficient `k1`:**
  - `xn = p_cam.x / d`, `yn = -p_cam.y / d` where `d = -p_cam.z > 0`
  - `r2 = xn^2 + yn^2`
  - `xd = xn * (1 + k1 * r2)`, `yd = yn * (1 + k1 * r2)`
  - `u = fx * xd + cx`, `v = fy * yd + cy`
- **Solved pose representation:**
  - `position: [x, y, z]` is the camera center in world coordinates.
  - `rotation: [x, y, z, w]` is a unit quaternion rotating camera-local vectors into world coordinates (`R_cw`), matching Formora entity transforms.
  - Solving fixes frame 0 at the origin with identity rotation and unit scale up to the global similarity transform; `tracking.apply` sets physical scale (`--distance-m`) and optional origin (`--origin-track`).
- **Pixel coordinates:** zero-based `(x, y)` from the top-left corner (`0 <= x < width`, `0 <= y < height`).
- **Determinism:** all transcendental math uses `libm`, iteration uses `BTreeMap`/`BTreeSet` (zero `HashMap`), RANSAC uses `SplitMix64(seed)`, and `-0.0` is canonicalized to `0.0`. Running `tracking.solve` twice with the same `--seed` yields byte-identical JSON.

## Tracking Clip Storage

`tracking.clip_add` stores source media bytes content-addressed by SHA-256 in the project's `assets/<sha256>` folder:

- **AVI files:** decoded via the `formora-media` RIFF `AVI ` (`MJPG` / `MPNG`) demuxer and decoder.
- **Frame directories:** sorted PNG or OpenEXR frames (`000000.png`, `000001.png`, ... or sorted frame filenames) are ingested into `assets/<sha256>`.

## Tracking and Solving Algorithms

- **Detection (`tracking.detect`):** Shi-Tomasi minimum-eigenvalue corner detector on grayscale luminance with Scharr gradients, Gaussian tensor smoothing, non-maximum suppression, deterministic `(score DESC, y ASC, x ASC)` ordering, minimum distance filtering (`min_distance_px`, default `8.0`), and quadratic subpixel refinement.
- **Tracking (`tracking.track`):** coarse-to-fine multi-level pyramidal Lucas-Kanade optical flow anchored on the starting frame template patch with bilinear subpixel interpolation, central-difference gradients, and iterative Gauss-Newton refinement. Every frame checks Zero-Mean Normalized Cross-Correlation (ZNCC) confidence; when confidence drops below `min_confidence` (default `0.8`), or the patch exits the image or becomes ill-conditioned, the track stops and records its last valid frame as `end_frame` without guessing.
- **Camera Solve (`tracking.solve`):**
  1. Requires at least `8` valid tracks spanning `>= 2` frames (`tracking.not_enough_tracks`).
  2. Rejects stationary cameras and pure rotations (median triangulation parallax `< 0.5°` or rotation-only residual explanation) with `tracking.degenerate_motion`.
  3. Deterministic seeded RANSAC (`SplitMix64(seed)`) Hartley-normalized 8-point Essential matrix estimation with singular-value projection onto `diag(1, 1, 0)`, 4-pose chirality check, and DLT triangulation selects the initial two-view pair.
  4. Incremental frame registration uses seeded RANSAC PnP (Hartley-normalized 6-point DLT + Gauss-Newton pose polish) and multi-view DLT triangulation.
  5. Global Levenberg-Marquardt Bundle Adjustment with Schur complement eliminates 3D points, optimizes `SO(3)` camera poses and 3D points with robust Cauchy loss, classifies outlier tracks, and performs a final L2 polish on inliers.
  6. Emits warning `tracking.high_reprojection_error` when mean inlier reprojection error exceeds `2.0` pixels.

## Spline Masks

A spline mask (`Scene::masks`) consists of:

- `width`, `height`: canvas dimensions in pixels (`1..=8192`).
- `feather`: Gaussian feather radius in pixels (`0.0..=500.0`, default `0.0`).
- `splines`: ordered list of closed cubic Bezier splines (`closed: true`), each with:
  - `mode`: `"add"` (default) or `"subtract"`, accumulated and clamped to `[0.0, 1.0]`.
  - `points`: base vertex list of `{ pos: [x, y], handle_in: [dx, dy], handle_out: [dx, dy] }`. Handles are **relative offsets** from `pos`.
  - `keyframes`: optional list of `{ frame: u64, points: [...] }` sorted by frame. Between bracketing keyframes, vertices interpolate linearly; outside `[first, last]`, the boundary keyframe is held.

Rasterization uses adaptive de Casteljau flattening (flatness `<= 0.15` px), non-zero winding scanline fill with `8` vertical subpixel samples and exact horizontal edge coverage, additive/subtractive accumulation clamped to `[0, 1]`, and optional separable Gaussian feathering.

## Compositor Integration

The compositor graph supports the `spline_mask` node:

| Type | Inputs | Outputs | Parameters |
|---|---|---|---|
| `spline_mask` | — | `mask: mask` | `mask` (string, required): ID of a mask in `scene.masks` |

`spline_mask` evaluates the referenced mask at the current render frame index.

## Limits

| Rule | Limit |
|---|---|
| Clip / mask dimensions | `1..=8192 × 1..=8192` pixels |
| `frame_dir` clip frame count | `1..=100_000` frames (`limit.exceeded` above) |
| Frame file size (PNG/EXR) | `<= 64 MiB` (`limit.exceeded` above) |
| AVI clip file size | `<= 2 GiB` (`limit.exceeded` above) |
| Tracks per clip | `<= 4096` (`limit.exceeded` above) |
| Observations per track | `<= 100_000` (`limit.exceeded` above) |
| `tracking.detect` `max` | `1..=10000` (default `200`) |
| `tracking.track` `min_confidence` | finite, `0.0..=1.0` (default `0.8`) |
| Minimum valid tracks for solve | `8` tracks with `>= 2` frames |
| Minimum parallax angle for solve | `0.5°` median triangulation angle |
| `focal_length_mm`, `sensor_width_mm` | finite, `> 0.0` |
| `tracking.apply` `distance_m` | finite, `> 0.0` (default `1.0`) |
| `mask.set` `feather` | finite, `0.0..=500.0` px |
| `mask.set` spline vertices | `>= 3` vertices per closed spline |
| `mask.render` frame range | inclusive `[start, end]`, max `1_000_000` frames |

## Operations

| Operation | Effect | Project | Purpose |
|---|---|---|---|
| `tracking.clip_add` | edit | required | Import an AVI video or frame directory as a content-addressed tracking clip. |
| `tracking.detect` | edit | required | Detect Shi-Tomasi feature points with subpixel refinement on one frame. |
| `tracking.track` | edit | required | Track feature points across frames with pyramidal LK and ZNCC confidence. |
| `tracking.set_tracks` | edit | required | Directly write or replace 2D track observations (`frame -> [x, y]`). |
| `tracking.solve` | edit | required | Solve camera path and 3D points with deterministic RANSAC + Bundle Adjustment. |
| `tracking.apply` | edit | required | Align scale/origin and write solved camera curves onto a sequence. |
| `mask.set` | edit | required | Create or update a keyframed closed cubic Bezier spline mask. |
| `mask.render` | external | required | Rasterize a spline mask over `[start, end]` as grayscale PNG frames. |

## Error and Warning Codes

| Code | Kind | Meaning |
|---|---|---|
| `mask.invalid_parameter` | error | A mask dimension, feather, spline vertex, handle, keyframe, or frame range is invalid. |
| `mask.not_found` | error | No spline mask has the given ID. |
| `tracking.clip_exists` | error | A tracking clip with the given ID already exists. |
| `tracking.clip_not_found` | error | No tracking clip has the given ID. |
| `tracking.degenerate_motion` | error | Camera is stationary or exhibits insufficient translation parallax (e.g. pure rotation). |
| `tracking.high_reprojection_error` | warning | Mean inlier reprojection error exceeded `2.0` pixels. |
| `tracking.invalid_parameter` | error | A tracking parameter, observation coordinate, track reference, or frame index is invalid. |
| `tracking.not_enough_tracks` | error | Fewer than 8 valid tracks span at least 2 frames. |
| `tracking.not_solved` | error | `tracking.apply` was called before `tracking.solve` produced a camera solution. |
