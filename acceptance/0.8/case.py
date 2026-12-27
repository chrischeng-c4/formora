"""0.8: image and video production end-to-end acceptance case. See Epic #9."""

from __future__ import annotations

import json
import math
import struct
import sys
import wave
import zlib
from pathlib import Path

WIDTH = 640
HEIGHT = 360
FPS_NUM = 24
FPS_DEN = 1
FRAMES = 96
SAMPLE_RATE = 48_000
DURATION_S = FRAMES / (FPS_NUM / FPS_DEN)  # 4.0
EXPECTED_SAMPLES = int(round(SAMPLE_RATE * DURATION_S))  # 192_000
CUT_FRAME = 48
STROKE_SAMPLE_X = 320
STROKE_SAMPLE_Y = 180


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def _decode_png(data: bytes) -> tuple[int, int, int, int, bytes]:
    """Decode a non-interlaced PNG into (width, height, bit_depth, color_type, raw_pixels)."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "invalid PNG signature"
    pos = 8
    width = height = bit_depth = color_type = compression = filter_method = interlace = 0
    idat = bytearray()
    saw_ihdr = False
    saw_iend = False
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        chunk_type = data[pos + 4 : pos + 8]
        chunk_data = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if chunk_type == b"IHDR":
            width, height, bit_depth, color_type, compression, filter_method, interlace = struct.unpack(
                ">IIBBBBB", chunk_data
            )
            saw_ihdr = True
        elif chunk_type == b"IDAT":
            idat.extend(chunk_data)
        elif chunk_type == b"IEND":
            saw_iend = True
            break
    assert saw_ihdr and saw_iend, "PNG missing IHDR or IEND"
    assert compression == 0 and filter_method == 0 and interlace == 0, "unsupported PNG encoding"
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[color_type]
    bpp = max(1, (channels * bit_depth + 7) // 8)
    stride = (width * channels * bit_depth + 7) // 8
    raw = zlib.decompress(bytes(idat))
    assert len(raw) == height * (1 + stride), f"unexpected PNG payload size: {len(raw)}"
    out = bytearray(height * stride)
    for y in range(height):
        filt = raw[y * (1 + stride)]
        row_in = raw[y * (1 + stride) + 1 : (y + 1) * (1 + stride)]
        row_out = y * stride
        prev_out = (y - 1) * stride
        if filt == 0:
            out[row_out : row_out + stride] = row_in
        elif filt == 1:
            for x in range(stride):
                left = out[row_out + x - bpp] if x >= bpp else 0
                out[row_out + x] = (row_in[x] + left) & 0xFF
        elif filt == 2:
            for x in range(stride):
                up = out[prev_out + x] if y > 0 else 0
                out[row_out + x] = (row_in[x] + up) & 0xFF
        elif filt == 3:
            for x in range(stride):
                left = out[row_out + x - bpp] if x >= bpp else 0
                up = out[prev_out + x] if y > 0 else 0
                out[row_out + x] = (row_in[x] + ((left + up) >> 1)) & 0xFF
        elif filt == 4:
            for x in range(stride):
                left = out[row_out + x - bpp] if x >= bpp else 0
                up = out[prev_out + x] if y > 0 else 0
                up_left = out[prev_out + x - bpp] if (y > 0 and x >= bpp) else 0
                out[row_out + x] = (row_in[x] + _paeth(left, up, up_left)) & 0xFF
        else:
            raise AssertionError(f"unknown PNG filter type: {filt}")
    return width, height, bit_depth, color_type, bytes(out)


def _png_rgb_rmse(path_a: Path, path_b: Path) -> float:
    wa, ha, da, ca, pa = _decode_png(path_a.read_bytes())
    wb, hb, db, cb, pb = _decode_png(path_b.read_bytes())
    assert (wa, ha) == (wb, hb), f"frame size mismatch: {(wa, ha)} vs {(wb, hb)}"
    assert da == 8 and db == 8, f"expected 8-bit PNGs, got {da} and {db}"
    assert ca in (2, 6) and cb in (2, 6), f"expected RGB/RGBA PNGs, got {ca} and {cb}"
    cha = 3 if ca == 2 else 4
    chb = 3 if cb == 2 else 4
    n_pixels = wa * ha
    sq_sum = 0.0
    for i in range(n_pixels):
        ia = i * cha
        ib = i * chb
        for c in range(3):
            diff = (pa[ia + c] - pb[ib + c]) / 255.0
            sq_sum += diff * diff
    return math.sqrt(sq_sum / (n_pixels * 3))


def _wav_peak(path: Path) -> tuple[int, int, int, float]:
    with wave.open(str(path), "rb") as w:
        channels = w.getnchannels()
        sampwidth = w.getsampwidth()
        rate = w.getframerate()
        nframes = w.getnframes()
        raw = w.readframes(nframes)
    assert sampwidth == 2, f"expected 16-bit PCM WAV, got {sampwidth * 8}-bit"
    count = len(raw) // 2
    samples = struct.unpack(f"<{count}h", raw)
    peak = max((abs(s) for s in samples), default=0) / 32768.0
    return channels, rate, nframes, peak


def _look_at_quat(eye: tuple[float, float, float], target: tuple[float, float, float]) -> list[float]:
    """Return unit quaternion [x, y, z, w] orienting a -Z forward, +Y up camera from eye to target."""
    fx, fy, fz = target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]
    fl = math.sqrt(fx * fx + fy * fy + fz * fz)
    assert fl > 0.0
    fwd = (fx / fl, fy / fl, fz / fl)
    up_ref = (0.0, 0.0, 1.0)
    rx = fwd[1] * up_ref[2] - fwd[2] * up_ref[1]
    ry = fwd[2] * up_ref[0] - fwd[0] * up_ref[2]
    rz = fwd[0] * up_ref[1] - fwd[1] * up_ref[0]
    rl = math.sqrt(rx * rx + ry * ry + rz * rz)
    if rl < 1e-6:
        up_ref = (0.0, 1.0, 0.0)
        rx = fwd[1] * up_ref[2] - fwd[2] * up_ref[1]
        ry = fwd[2] * up_ref[0] - fwd[0] * up_ref[2]
        rz = fwd[0] * up_ref[1] - fwd[1] * up_ref[0]
        rl = math.sqrt(rx * rx + ry * ry + rz * rz)
    right = (rx / rl, ry / rl, rz / rl)
    up = (
        right[1] * fwd[2] - right[2] * fwd[1],
        right[2] * fwd[0] - right[0] * fwd[2],
        right[0] * fwd[1] - right[1] * fwd[0],
    )
    z_axis = (-fwd[0], -fwd[1], -fwd[2])
    m00, m01, m02 = right[0], up[0], z_axis[0]
    m10, m11, m12 = right[1], up[1], z_axis[1]
    m20, m21, m22 = right[2], up[2], z_axis[2]
    trace = m00 + m11 + m22
    if trace > 0.0:
        s = 0.5 / math.sqrt(trace + 1.0)
        w = 0.25 / s
        x = (m21 - m12) * s
        y = (m02 - m20) * s
        z = (m10 - m01) * s
    elif m00 > m11 and m00 > m22:
        s = 2.0 * math.sqrt(1.0 + m00 - m11 - m22)
        w = (m21 - m12) / s
        x = 0.25 * s
        y = (m01 + m10) / s
        z = (m02 + m20) / s
    elif m11 > m22:
        s = 2.0 * math.sqrt(1.0 + m11 - m00 - m22)
        w = (m02 - m20) / s
        x = (m01 + m10) / s
        y = 0.25 * s
        z = (m12 + m21) / s
    else:
        s = 2.0 * math.sqrt(1.0 + m22 - m00 - m11)
        w = (m10 - m01) / s
        x = (m02 + m20) / s
        y = (m12 + m21) / s
        z = 0.25 * s
    norm = math.sqrt(x * x + y * y + z * z + w * w)
    return [round(x / norm, 8), round(y / norm, 8), round(z / norm, 8), round(w / norm, 8)]


def _check_ok(output) -> None:
    data = output.json()
    assert data.get("ok") is True, f"operation failed: {data}"


def define(case) -> None:
    film = case.chain("film")
    d = film.dir
    project = str(d / "film.formora")
    job_dir = d / "out" / "job1"
    draw_dir = d / "out" / "draw"
    comp_dir = d / "out" / "comp"
    mask_dir = d / "out" / "mask"
    wav_path = d / "tone.wav"
    avi_path = d / "short.avi"
    extract_dir = d / "out" / "extracted"

    # Step 1: project init + batch creating ground, two distinct colored cubes, light, cam_a, cam_b + validate
    film.step("init", case.formora("project", "init", "--project", project), check=_check_ok)

    cam_a_rot = _look_at_quat((0.0, -4.5, 1.4), (0.0, 0.0, 1.0))
    cam_b_rot = _look_at_quat((0.0, 4.5, 1.4), (0.0, 0.0, 1.0))
    batch_ops = {
        "operations": [
            {
                "operation": "material.set",
                "input": {
                    "id": "mat_ground",
                    "base_color": [0.25, 0.25, 0.28, 1.0],
                    "roughness": 0.9,
                    "metallic": 0.0,
                },
            },
            {
                "operation": "material.set",
                "input": {
                    "id": "mat_warm",
                    "base_color": [0.95, 0.75, 0.10, 1.0],
                    "roughness": 0.4,
                    "metallic": 0.0,
                },
            },
            {
                "operation": "material.set",
                "input": {
                    "id": "mat_cool",
                    "base_color": [0.05, 0.35, 0.95, 1.0],
                    "roughness": 0.4,
                    "metallic": 0.0,
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "ground",
                    "kind": "cube",
                    "translation": [0.0, 0.0, -0.5],
                    "scale": [16.0, 16.0, 1.0],
                    "material": "mat_ground",
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "cube_a",
                    "kind": "cube",
                    "translation": [0.0, -1.0, 1.0],
                    "scale": [3.5, 0.6, 2.5],
                    "material": "mat_warm",
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "cube_b",
                    "kind": "cube",
                    "translation": [0.0, 1.0, 1.0],
                    "scale": [3.5, 0.6, 2.5],
                    "material": "mat_cool",
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "key_light",
                    "kind": "light",
                    "translation": [4.0, -5.0, 6.0],
                    "color": [1.0, 0.98, 0.95],
                    "intensity": 120.0,
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "fill_light",
                    "kind": "light",
                    "translation": [-4.0, 5.0, 6.0],
                    "color": [0.95, 0.97, 1.0],
                    "intensity": 120.0,
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "cam_a",
                    "kind": "camera",
                    "translation": [0.0, -4.5, 1.4],
                    "rotation": cam_a_rot,
                    "near": 0.1,
                    "far": 200.0,
                    "vertical_fov_degrees": 55.0,
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "cam_b",
                    "kind": "camera",
                    "translation": [0.0, 4.5, 1.4],
                    "rotation": cam_b_rot,
                    "near": 0.1,
                    "far": 200.0,
                    "vertical_fov_degrees": 55.0,
                },
            },
        ]
    }
    film.step(
        "build-scene",
        case.formora("batch", "--project", project, "--input", "-"),
        input=json.dumps(batch_ops),
        check=_check_ok,
    )
    film.step("validate", case.formora("validate", "--project", project))

    # Step 2: sequence create + set_cuts (0 -> cam_a, 48 -> cam_b)
    film.step(
        "sequence-create",
        case.formora(
            "sequence",
            "create",
            "--project",
            project,
            "--id",
            "main",
            "--fps-num",
            str(FPS_NUM),
            "--fps-den",
            str(FPS_DEN),
            "--frames",
            str(FRAMES),
        ),
        check=_check_ok,
    )
    film.step(
        "sequence-set-cuts",
        case.formora(
            "ops",
            "run",
            "sequence.set_cuts",
            "--project",
            project,
            "--input",
            "-",
        ),
        input=json.dumps(
            {
                "sequence": "main",
                "cuts": [
                    {"frame": 0, "camera": "cam_a"},
                    {"frame": CUT_FRAME, "camera": "cam_b"},
                ],
            }
        ),
        check=_check_ok,
    )

    # Step 3: sequence evaluate at 47 (cam_a) and 48 (cam_b)
    def check_cam(expected: str):
        def _check(output) -> None:
            data = output.json()
            assert data.get("ok") is True, f"sequence.evaluate failed: {data}"
            cam = data["result"]["camera"]
            assert cam == expected, f"expected camera {expected!r}, got {cam!r}"

        return _check

    film.step(
        "sequence-eval-47",
        case.formora(
            "sequence",
            "evaluate",
            "--project",
            project,
            "--sequence",
            "main",
            "--frame",
            "47",
        ),
        check=check_cam("cam_a"),
    )
    film.step(
        "sequence-eval-48",
        case.formora(
            "sequence",
            "evaluate",
            "--project",
            project,
            "--sequence",
            "main",
            "--frame",
            "48",
        ),
        check=check_cam("cam_b"),
    )

    # Step 4: render-queue create (cpu, exr, 640x360), partial run 24, resume to 96, verify
    film.step(
        "rq-create",
        case.formora(
            "render-queue",
            "create",
            "--project",
            project,
            "--sequence",
            "main",
            "--output",
            str(job_dir),
            "--width",
            str(WIDTH),
            "--height",
            str(HEIGHT),
            "--format",
            "exr",
            "--engine",
            "cpu",
        ),
        check=_check_ok,
    )
    film.step(
        "rq-run-24",
        case.formora("render-queue", "run", "--job", str(job_dir), "--max-frames", "24"),
        timeout=120.0,
        check=_check_ok,
    )

    def check_rq_done(expected_done: int):
        def _check(output) -> None:
            data = output.json()
            assert data.get("ok") is True, f"render_queue.status failed: {data}"
            done = data["result"]["done_count"]
            assert done == expected_done, f"expected done_count == {expected_done}, got {done} ({data['result']})"

        return _check

    film.step(
        "rq-status-24",
        case.formora("render-queue", "status", "--job", str(job_dir)),
        check=check_rq_done(24),
    )
    film.step(
        "rq-run-all",
        case.formora("render-queue", "run", "--job", str(job_dir)),
        timeout=180.0,
        check=_check_ok,
    )
    film.step(
        "rq-status-96",
        case.formora("render-queue", "status", "--job", str(job_dir)),
        check=check_rq_done(FRAMES),
    )
    film.step(
        "rq-verify",
        case.formora("render-queue", "verify", "--job", str(job_dir)),
        check=_check_ok,
    )

    # Step 5: 2D drawing overlay with a bright red horizontal stroke through (320, 180)
    film.step(
        "drawing-create",
        case.formora(
            "drawing",
            "create",
            "--project",
            project,
            "--id",
            "overlay",
            "--width",
            str(WIDTH),
            "--height",
            str(HEIGHT),
        ),
        check=_check_ok,
    )
    film.step(
        "drawing-add-strokes",
        case.formora(
            "drawing",
            "add-strokes",
            "--project",
            project,
            "--input",
            "-",
        ),
        input=json.dumps(
            {
                "drawing": "overlay",
                "layer": "ink",
                "frame": 0,
                "strokes": [
                    {
                        "points": [[120, STROKE_SAMPLE_Y], [520, STROKE_SAMPLE_Y]],
                        "width": 24,
                        "color": [1.0, 0.0, 0.0, 1.0],
                        "closed": False,
                    }
                ],
            }
        ),
        check=_check_ok,
    )
    film.step(
        "drawing-render",
        case.formora(
            "drawing",
            "render",
            "--project",
            project,
            "--drawing",
            "overlay",
            "--start",
            "0",
            "--end",
            "0",
            "--output",
            str(draw_dir),
        ),
        check=_check_ok,
    )

    # Step 6: compositor node graph (EXR sequence -> exposure -> alpha_over red overlay -> output)
    # + render 96 PNG frames + image.sample checks R > 0.9, G < 0.1
    comp_graph = {
        "id": "comp_main",
        "nodes": {
            "bg": {
                "type": "sequence_input",
                "params": {
                    "dir": str(job_dir / "frames"),
                    "pass": "color",
                    "colorspace": "auto",
                },
            },
            "exp": {
                "type": "exposure",
                "params": {"stops": 0.25},
            },
            "fg": {
                "type": "image_input",
                "params": {
                    "path": str(draw_dir / "000000.png"),
                    "colorspace": "srgb",
                },
            },
            "over": {
                "type": "alpha_over",
                "params": {"factor": 1.0},
            },
            "out": {"type": "output"},
        },
        "links": [
            {"from_node": "bg", "from_socket": "image", "to_node": "exp", "to_socket": "image"},
            {"from_node": "exp", "from_socket": "image", "to_node": "over", "to_socket": "bg"},
            {"from_node": "fg", "from_socket": "image", "to_node": "over", "to_socket": "fg"},
            {"from_node": "over", "from_socket": "image", "to_node": "out", "to_socket": "image"},
        ],
    }
    film.step(
        "composite-set-graph",
        case.formora("ops", "run", "composite.set_graph", "--project", project, "--input", "-"),
        input=json.dumps(comp_graph),
        check=_check_ok,
    )
    film.step(
        "composite-render",
        case.formora(
            "composite",
            "render",
            "--project",
            project,
            "--graph",
            "comp_main",
            "--start",
            "0",
            "--end",
            str(FRAMES - 1),
            "--format",
            "png",
            "--output",
            str(comp_dir),
            "--threads",
            "2",
        ),
        timeout=180.0,
        check=_check_ok,
    )

    def check_red_sample(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"image.sample failed: {data}"
        res = data["result"]
        rgb = res.get("rgb") or res.get("color") or res.get("value") or res.get("linear")
        assert isinstance(rgb, list) and len(rgb) >= 3, f"unexpected image.sample result: {res}"
        r, g = float(rgb[0]), float(rgb[1])
        assert r > 0.9 and g < 0.1, f"expected red pixel (R>0.9, G<0.1), got {rgb}"

    film.step(
        "image-sample-red",
        case.formora(
            "image",
            "sample",
            "--file",
            str(comp_dir / "000000.png"),
            "--x",
            str(STROKE_SAMPLE_X),
            "--y",
            str(STROKE_SAMPLE_Y),
        ),
        check=check_red_sample,
    )

    # Smoke chain for #194: mask.set -> mask.render and tracking.clip_add -> tracking.detect
    mask_payload = {
        "id": "smoke_mask",
        "width": 64,
        "height": 36,
        "feather": 1.5,
        "splines": [
            {
                "id": "rect",
                "closed": True,
                "mode": "add",
                "points": [
                    {"pos": [16.0, 9.0]},
                    {"pos": [48.0, 9.0]},
                    {"pos": [48.0, 27.0]},
                    {"pos": [16.0, 27.0]},
                ],
            }
        ],
    }
    film.step(
        "mask-set",
        case.formora("ops", "run", "mask.set", "--project", project, "--input", "-"),
        input=json.dumps(mask_payload),
        check=_check_ok,
    )
    film.step(
        "mask-render",
        case.formora(
            "mask",
            "render",
            "--project",
            project,
            "--mask",
            "smoke_mask",
            "--start",
            "0",
            "--end",
            "0",
            "--output",
            str(mask_dir),
        ),
        check=_check_ok,
    )
    film.step(
        "tracking-clip-add",
        case.formora(
            "tracking",
            "clip-add",
            "--project",
            project,
            "--id",
            "smoke_clip",
            "--file",
            str(comp_dir),
        ),
        check=_check_ok,
    )
    film.step(
        "tracking-detect",
        case.formora(
            "tracking",
            "detect",
            "--project",
            project,
            "--clip",
            "smoke_clip",
            "--frame",
            "0",
            "--max",
            "8",
        ),
        check=_check_ok,
    )

    # Step 7: generate 4s 48kHz 1kHz sine WAV, import audio + media, create edit + add clips with 12-frame fade-in
    wav_gen = (
        "import math, struct, wave; "
        f"sr={SAMPLE_RATE}; n={EXPECTED_SAMPLES}; freq=1000.0; amp=0.5; "
        f"w=wave.open({str(wav_path)!r}, 'wb'); w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr); "
        "w.writeframes(b''.join(struct.pack('<h', int(round(amp*32767.0*math.sin(2.0*math.pi*freq*i/sr)))) for i in range(n))); "
        "w.close()"
    )
    film.step("gen-wav", [sys.executable, "-c", wav_gen])
    film.step(
        "audio-import",
        case.formora("audio", "import", "--project", project, "--id", "tone", "--file", str(wav_path)),
        check=_check_ok,
    )
    film.step(
        "media-import",
        case.formora("media", "import", "--project", project, "--id", "comp_seq", "--file", str(comp_dir)),
        check=_check_ok,
    )
    film.step(
        "edit-create",
        case.formora(
            "edit",
            "create",
            "--project",
            project,
            "--id",
            "cut",
            "--fps-num",
            str(FPS_NUM),
            "--fps-den",
            str(FPS_DEN),
            "--width",
            str(WIDTH),
            "--height",
            str(HEIGHT),
            "--sample-rate",
            str(SAMPLE_RATE),
        ),
        check=_check_ok,
    )
    film.step(
        "edit-add-video",
        case.formora(
            "edit",
            "add-clip",
            "--project",
            project,
            "--edit",
            "cut",
            "--id",
            "vclip",
            "--track",
            "v1",
            "--media",
            "comp_seq",
            "--at",
            "0",
            "--source-start",
            "0",
            "--frames",
            str(FRAMES),
        ),
        check=_check_ok,
    )
    film.step(
        "edit-add-audio",
        case.formora(
            "edit",
            "add-clip",
            "--project",
            project,
            "--edit",
            "cut",
            "--id",
            "aclip",
            "--track",
            "a1",
            "--media",
            "tone",
            "--at",
            "0",
            "--source-start",
            "0",
            "--frames",
            str(FRAMES),
            "--fade-in-frames",
            "12",
        ),
        check=_check_ok,
    )

    # Step 8: edit render -> short.avi
    film.step(
        "edit-render",
        case.formora(
            "edit",
            "render",
            "--project",
            project,
            "--edit",
            "cut",
            "--codec",
            "png",
            "--output",
            str(avi_path),
            "--overwrite",
            "true",
        ),
        timeout=180.0,
        check=_check_ok,
    )

    # Step 9: video probe checks frames==96, sample_rate==48000, samples==192000, duration==4.0
    def check_probe(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"video.probe failed: {data}"
        res = data["result"]
        assert res["frames"] == FRAMES, f"expected frames=={FRAMES}, got {res}"
        assert res["sample_rate"] == SAMPLE_RATE, f"expected sample_rate=={SAMPLE_RATE}, got {res}"
        assert res["samples"] == EXPECTED_SAMPLES, f"expected samples=={EXPECTED_SAMPLES}, got {res}"
        assert abs(float(res["duration"]) - DURATION_S) < 1e-6, (
            f"expected duration=={DURATION_S}, got {res}"
        )

    film.step(
        "video-probe",
        case.formora("video", "probe", "--file", str(avi_path)),
        check=check_probe,
    )

    # Step 10: video extract-frames -> RMSE(frame 47, frame 48) > 0.05 and audio peak > 0.1
    def check_extracted(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"video.extract_frames failed: {data}"
        f47 = extract_dir / "000047.png"
        f48 = extract_dir / "000048.png"
        wav_out = extract_dir / "audio.wav"
        assert f47.is_file() and f48.is_file(), "missing extracted frames 47/48"
        assert wav_out.is_file(), "missing extracted audio.wav"
        rmse = _png_rgb_rmse(f47, f48)
        assert rmse > 0.05, f"expected cut RMSE > 0.05 between frames 47 and 48, got {rmse:.6f}"
        _ch, rate, nframes, peak = _wav_peak(wav_out)
        assert rate == SAMPLE_RATE, f"expected extracted sample_rate {SAMPLE_RATE}, got {rate}"
        assert nframes == EXPECTED_SAMPLES, f"expected extracted samples {EXPECTED_SAMPLES}, got {nframes}"
        assert peak > 0.1, f"expected extracted audio peak > 0.1, got {peak:.6f}"

    film.step(
        "video-extract-frames",
        case.formora(
            "video",
            "extract-frames",
            "--file",
            str(avi_path),
            "--output",
            str(extract_dir),
        ),
        timeout=120.0,
        check=check_extracted,
    )
