"""0.7: world and scene generation end-to-end acceptance case. See Epic #8."""

from __future__ import annotations

import json
import math
import struct
import zlib
from pathlib import Path

SEED = 7
MIN_INSTANCES = 100_000
MIN_FLIGHT_DISTANCE_M = 3000.0
BUDGET_MIB = 512.0
BUDGET_BYTES = int(BUDGET_MIB * 1024 * 1024)
RAW_WORLD_MIN_BYTES = 1024 * 1024 * 1024
RENDER_WIDTH = 320
RENDER_HEIGHT = 180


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


def _point_to_segment_dist_sq_2d(
    px: float, py: float, ax: float, ay: float, bx: float, by: float
) -> float:
    vx = bx - ax
    vy = by - ay
    denom = vx * vx + vy * vy
    if denom == 0.0:
        return (px - ax) ** 2 + (py - ay) ** 2
    t = max(0.0, min(1.0, ((px - ax) * vx + (py - ay) * vy) / denom))
    cx = ax + t * vx
    cy = ay + t * vy
    return (px - cx) ** 2 + (py - cy) ** 2


def _flight_distance_m(waypoints: list[list[float]]) -> float:
    total = 0.0
    for a, b in zip(waypoints, waypoints[1:]):
        total += math.sqrt((b[0] - a[0]) ** 2 + (b[1] - a[1]) ** 2 + (b[2] - a[2]) ** 2)
    return total


def _look_at_quat(eye: tuple[float, float, float], target: tuple[float, float, float]) -> list[float]:
    """Return unit quaternion [x, y, z, w] orienting a -Z forward, +Y up camera from eye to target."""
    fx, fy, fz = target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]
    fl = math.sqrt(fx * fx + fy * fy + fz * fz)
    assert fl > 0.0
    fwd = (fx / fl, fy / fl, fz / fl)
    up_ref = (0.0, 0.0, 1.0)
    # right = normalize(fwd x up_ref)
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
    # up = right x fwd
    ux = right[1] * fwd[2] - right[2] * fwd[1]
    uy = right[2] * fwd[0] - right[0] * fwd[2]
    uz = right[0] * fwd[1] - right[1] * fwd[0]
    # Camera local axes: +X = right, +Y = up, +Z = -fwd
    m00, m01, m02 = right[0], ux, -fwd[0]
    m10, m11, m12 = right[1], uy, -fwd[1]
    m20, m21, m22 = right[2], uz, -fwd[2]
    trace = m00 + m11 + m22
    if trace > 0.0:
        s = math.sqrt(trace + 1.0) * 2.0
        w = 0.25 * s
        x = (m21 - m12) / s
        y = (m02 - m20) / s
        z = (m10 - m01) / s
    elif m00 > m11 and m00 > m22:
        s = math.sqrt(1.0 + m00 - m11 - m22) * 2.0
        w = (m21 - m12) / s
        x = 0.25 * s
        y = (m01 + m10) / s
        z = (m02 + m20) / s
    elif m11 > m22:
        s = math.sqrt(1.0 + m11 - m00 - m22) * 2.0
        w = (m02 - m20) / s
        x = (m01 + m10) / s
        y = 0.25 * s
        z = (m12 + m21) / s
    else:
        s = math.sqrt(1.0 + m22 - m00 - m11) * 2.0
        w = (m10 - m01) / s
        x = (m02 + m20) / s
        y = (m12 + m21) / s
        z = 0.25 * s
    norm = math.sqrt(x * x + y * y + z * z + w * w)
    return [round(x / norm, 8), round(y / norm, 8), round(z / norm, 8), round(w / norm, 8)]


def _asset_hashes(project_dir: Path) -> list[str]:
    assets_dir = project_dir / "assets"
    if not assets_dir.is_dir():
        return []
    return sorted(p.name for p in assets_dir.iterdir() if p.is_file())


def _build_world_steps(
    chain,
    case,
    prefix: str,
    project: str,
    report_path: Path,
    forest_fixture: Path,
    flight_fixture: Path,
    *,
    capture_checks: bool,
) -> None:
    def check_ok(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"operation failed: {data}"

    def check_pcg_generate(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"pcg.generate failed: {data}"
        result = data["result"]
        total = result["instance_count"]
        assert total >= MIN_INSTANCES, f"expected >= {MIN_INSTANCES} instances, got {total}"

    def check_pcg_road_exclusion(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"pcg.query failed: {data}"
        doc = json.loads((Path(project) / "project.json").read_text(encoding="utf-8"))
        scene_doc = doc.get("scene", doc)
        corridor = scene_doc["exclusion_shapes"]["road-main"]
        pts = corridor["points"]
        half_w = float(corridor["half_width_m"])
        half_w_sq = (half_w - 1e-6) ** 2
        inside = []
        for inst in data["result"]["instances"]:
            px, py = float(inst["position"][0]), float(inst["position"][1])
            for a, b in zip(pts, pts[1:]):
                if _point_to_segment_dist_sq_2d(px, py, a[0], a[1], b[0], b[1]) <= half_w_sq:
                    inside.append((px, py))
                    break
        assert not inside, f"found {len(inside)} instances inside road-main exclusion corridor: {inside[:5]}"

    def check_traverse(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"world.traverse failed: {data}"
        assert report_path.is_file(), f"missing report: {report_path}"
        report = json.loads(report_path.read_text(encoding="utf-8"))
        waypoints = json.loads(flight_fixture.read_text(encoding="utf-8"))
        dist = _flight_distance_m(waypoints)
        assert dist >= MIN_FLIGHT_DISTANCE_M, f"flight distance {dist:.2f} m < {MIN_FLIGHT_DISTANCE_M} m"
        raw_bytes = int(report["total_raw_bytes"])
        assert raw_bytes > RAW_WORLD_MIN_BYTES, (
            f"total_raw_bytes {raw_bytes} must exceed {RAW_WORLD_MIN_BYTES} (1024 MiB)"
        )
        ticks = report["ticks"]
        assert ticks, "traverse report has no ticks"
        max_resident = max(int(t["resident_bytes"]) for t in ticks)
        assert max_resident <= BUDGET_BYTES, (
            f"resident bytes {max_resident} exceeded budget {BUDGET_BYTES}"
        )
        missing = sum(int(t["missing_cells"]) for t in ticks)
        assert missing == 0, f"missing cells inside load_radius: {missing}"
        if capture_checks:
            assert int(report["peak_resident_bytes"]) <= BUDGET_BYTES

    def check_locate(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"world.locate failed: {data}"
        res = data["result"]
        assert "cell" in res and "local_offset_f32" in res, f"unexpected locate result: {res}"

    def check_precision(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"world.precision_check failed: {data}"
        assert data["result"]["passed"] is True, f"precision check failed: {data['result']}"

    # 1. project init
    chain.step(
        f"{prefix}project-init",
        case.formora("project", "init", "--project", project),
        check=check_ok,
    )
    # 2. terrain create (4096 m x 4096 m, 2 m spacing, fBm, amplitude 200 m, seed 7)
    chain.step(
        f"{prefix}terrain-create",
        case.formora(
            "terrain",
            "create",
            "--project",
            project,
            "--id",
            "land",
            "--size-m",
            "4096",
            "--spacing-m",
            "2",
            "--noise",
            "fbm",
            "--amplitude-m",
            "200",
            "--seed",
            str(SEED),
        ),
        timeout=120.0,
        check=check_ok,
    )
    # 3. terrain erode (hydraulic, 200k droplets, seed 7)
    chain.step(
        f"{prefix}terrain-erode",
        case.formora(
            "terrain",
            "erode",
            "--project",
            project,
            "--terrain",
            "land",
            "--kind",
            "hydraulic",
            "--droplets",
            "200000",
            "--seed",
            str(SEED),
        ),
        timeout=180.0,
        check=check_ok,
    )
    # 4. water create (ocean at sea level 0 m)
    chain.step(
        f"{prefix}water-create",
        case.formora(
            "water",
            "create",
            "--project",
            project,
            "--id",
            "sea",
            "--kind",
            "ocean",
            "--level-m",
            "0",
        ),
        check=check_ok,
    )
    # 5. road create
    chain.step(
        f"{prefix}road-create",
        case.formora(
            "road",
            "create",
            "--project",
            project,
            "--terrain",
            "land",
            "--id",
            "main",
            "--points",
            "[[-800,0],[0,100],[800,0]]",
            "--width-m",
            "8",
        ),
        timeout=120.0,
        check=check_ok,
    )
    # 6. building create
    chain.step(
        f"{prefix}building-create",
        case.formora(
            "building",
            "create",
            "--project",
            project,
            "--id",
            "house",
            "--footprint",
            "[[0,120],[10,120],[10,128],[0,128]]",
            "--floors",
            "3",
            "--floor-height-m",
            "3",
            "--seed",
            str(SEED),
        ),
        check=check_ok,
    )
    # 7. prototype mesh + PCG graph-set + generate + road exclusion query
    chain.step(
        f"{prefix}tree-prototype",
        case.formora(
            "mesh",
            "primitive-uv-sphere",
            "--project",
            project,
            "--mesh",
            "tree",
            "--radius",
            "2.0",
            "--segments",
            "280",
            "--rings",
            "240",
            "--translation",
            "0,135,12",
        ),
        timeout=120.0,
        check=check_ok,
    )
    chain.step(
        f"{prefix}pcg-graph-set",
        case.formora(
            "pcg",
            "graph-set",
            "--project",
            project,
            "--graph",
            "forest",
            "--input",
            str(forest_fixture),
        ),
        check=check_ok,
    )
    chain.step(
        f"{prefix}pcg-generate",
        case.formora(
            "pcg",
            "generate",
            "--project",
            project,
            "--graph",
            "forest",
            "--terrain",
            "land",
            "--seed",
            str(SEED),
        ),
        timeout=180.0,
        check=check_pcg_generate,
    )
    if capture_checks:
        chain.step(
            f"{prefix}pcg-road-exclusion",
            case.formora(
                "pcg",
                "query",
                "--project",
                project,
                "--graph",
                "forest",
                "--region",
                "-810,-20,810,120",
                "--limit",
                "10000",
            ),
            timeout=120.0,
            check=check_pcg_road_exclusion,
        )
    # 8. sky time + weather
    chain.step(
        f"{prefix}sky-time",
        case.formora(
            "sky",
            "time",
            "--project",
            project,
            "--latitude-degrees",
            "25.03",
            "--longitude-degrees",
            "121.56",
            "--utc",
            "2026-06-21T04:00:00Z",
        ),
        check=check_ok,
    )
    chain.step(
        f"{prefix}sky-weather",
        case.formora(
            "sky",
            "weather",
            "--project",
            project,
            "--preset",
            "clear",
        ),
        check=check_ok,
    )
    # 9. world partition + hlod-build
    chain.step(
        f"{prefix}world-partition",
        case.formora(
            "world",
            "partition",
            "--project",
            project,
            "--cell-m",
            "256",
        ),
        timeout=180.0,
        check=check_ok,
    )
    chain.step(
        f"{prefix}world-hlod-build",
        case.formora(
            "world",
            "hlod-build",
            "--project",
            project,
            "--levels",
            "2",
            "--triangle-ratio",
            "0.1",
        ),
        timeout=180.0,
        check=check_ok,
    )
    # 10. world traverse
    chain.step(
        f"{prefix}world-traverse",
        case.formora(
            "world",
            "traverse",
            "--project",
            project,
            "--path",
            str(flight_fixture),
            "--budget-mib",
            "512",
            "--load-radius-m",
            "768",
            "--report",
            str(report_path),
        ),
        timeout=180.0,
        check=check_traverse,
    )
    # Smoke checks for #188 large-world operations
    if capture_checks:
        chain.step(
            f"{prefix}world-locate",
            case.formora(
                "world",
                "locate",
                "--project",
                project,
                "--position",
                "1600,1600,220",
            ),
            check=check_locate,
        )
        chain.step(
            f"{prefix}world-precision-check",
            case.formora(
                "world",
                "precision-check",
                "--project",
                project,
            ),
            check=check_precision,
        )


def define(case) -> None:
    fixtures = case.root / "acceptance" / "0.7" / "fixtures"
    forest_fixture = fixtures / "forest.json"
    flight_fixture = fixtures / "flight.json"

    world = case.chain("world")
    w1 = str(world.dir / "w.formora")
    w2 = str(world.dir / "w2.formora")
    report1 = world.dir / "report.json"
    report2 = world.dir / "report2.json"

    # Steps 1-10 + #188 locate/precision smoke on w.formora
    _build_world_steps(
        world,
        case,
        "",
        w1,
        report1,
        forest_fixture,
        flight_fixture,
        capture_checks=True,
    )

    # Step 11: repeat with identical seed in w2.formora and compare report.json + ALL asset hashes
    _build_world_steps(
        world,
        case,
        "repeat-",
        w2,
        report2,
        forest_fixture,
        flight_fixture,
        capture_checks=False,
    )

    def check_determinism(output) -> None:
        r1 = report1.read_bytes()
        r2 = report2.read_bytes()
        assert r1 == r2, "report.json differs between identical seed=7 runs"
        h1 = _asset_hashes(Path(w1))
        h2 = _asset_hashes(Path(w2))
        assert h1, "no asset files found in w.formora/assets"
        assert h1 == h2, f"asset hashes differ: len {len(h1)} vs {len(h2)}"
        for name in h1:
            b1 = (Path(w1) / "assets" / name).read_bytes()
            b2 = (Path(w2) / "assets" / name).read_bytes()
            assert b1 == b2, f"asset content mismatch for {name}"

    world.step(
        "determinism-compare",
        case.formora("parity", "check", "--root", str(case.root)),
        check=check_determinism,
    )

    # Step 12: place cameras at start, midpoint, endpoint aimed at the house/center & render 320x180 PNGs
    waypoints = json.loads(flight_fixture.read_text(encoding="utf-8"))
    cam_specs = [
        ("start", tuple(waypoints[0]), (0.0, 124.0, 4.5)),
        ("mid", tuple(waypoints[len(waypoints) // 2]), (0.0, 124.0, 4.5)),
        ("end", tuple(waypoints[-1]), (0.0, 124.0, 4.5)),
    ]

    def check_ok(output) -> None:
        data = output.json()
        assert data.get("ok") is True, f"operation failed: {data}"

    for label, eye, target in cam_specs:
        cam_id = f"cam-{label}"
        out_png = world.dir / f"render-{label}.png"
        quat = _look_at_quat(eye, target)
        world.step(
            f"camera-{label}",
            case.formora(
                "scene",
                "create",
                "--project",
                w1,
                "--id",
                cam_id,
                "--kind",
                "camera",
                "--translation",
                ",".join(str(v) for v in eye),
                "--rotation",
                ",".join(str(v) for v in quat),
                "--near",
                "0.5",
                "--far",
                "10000",
                "--vertical-fov-degrees",
                "60",
            ),
            check=check_ok,
        )

        def make_png_check(png_path: Path):
            def check_png(output) -> None:
                data = output.json()
                assert data.get("ok") is True, f"render.image failed: {data}"
                assert png_path.is_file(), f"missing rendered PNG: {png_path}"
                w, h, bit_depth, color_type, pixels = _decode_png(png_path.read_bytes())
                assert (w, h) == (RENDER_WIDTH, RENDER_HEIGHT), (
                    f"expected {RENDER_WIDTH}x{RENDER_HEIGHT}, got {w}x{h}"
                )
                assert bit_depth == 8 and color_type in (2, 6), (
                    f"unexpected PNG format: bit_depth={bit_depth}, color_type={color_type}"
                )
                ch = 3 if color_type == 2 else 4
                colors = set()
                for i in range(0, len(pixels), ch):
                    colors.add((pixels[i], pixels[i + 1], pixels[i + 2]))
                    if len(colors) >= 2:
                        break
                assert len(colors) >= 2, f"rendered PNG {png_path.name} is monochrome: {colors}"

            return check_png

        world.step(
            f"render-{label}",
            case.formora(
                "render",
                "image",
                "--project",
                w1,
                "--view",
                f"camera:{cam_id}",
                "--width",
                str(RENDER_WIDTH),
                "--height",
                str(RENDER_HEIGHT),
                "--engine",
                "auto",
                "--overwrite",
                "true",
                "--output",
                str(out_png),
            ),
            timeout=120.0,
            check=make_png_check(out_png),
        )
