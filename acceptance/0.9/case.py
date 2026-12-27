"""0.9: production pipeline and three-platform delivery acceptance case. See Epic #10."""

from __future__ import annotations

import json
import os
import platform
import shutil
import struct
import sys
import zlib
from pathlib import Path

RENDER_WIDTH = 320
RENDER_HEIGHT = 180
USD_VOLUME_TOL = 1e-6
STAIRS_HEIGHT_TOL = 1e-9
STAIRS_STEPS = 10
STAIRS_STEP_HEIGHT = 0.18
STAIRS_EXPECTED_HEIGHT = STAIRS_STEPS * STAIRS_STEP_HEIGHT
DESKTOP_TRIANGLES_BUDGET = 2_000_000


def _host_target_triple() -> str:
    env_target = os.environ.get("FORMORA_EXPECTED_TARGET")
    if env_target:
        return env_target
    machine = platform.machine().lower()
    if machine in ("arm64", "aarch64"):
        arch = "aarch64"
    elif machine in ("x86_64", "amd64"):
        arch = "x86_64"
    else:
        arch = machine
    if sys.platform == "darwin":
        return f"{arch}-apple-darwin"
    if sys.platform.startswith("linux"):
        return f"{arch}-unknown-linux-gnu"
    if sys.platform == "win32":
        return f"{arch}-pc-windows-msvc"
    return f"{arch}-{sys.platform}"


def _host_cook_target() -> str:
    machine = platform.machine().lower()
    arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64"
    if sys.platform == "darwin":
        return f"macos-{arch}"
    if sys.platform.startswith("linux"):
        return f"linux-{arch}"
    if sys.platform == "win32":
        return f"windows-{arch}"
    return f"{sys.platform}-{arch}"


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
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", chunk_data)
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


def _assert_non_background_png(png_path: Path, expected_size: tuple[int, int] | None = None) -> None:
    assert png_path.is_file(), f"missing rendered PNG: {png_path}"
    w, h, bit_depth, color_type, pixels = _decode_png(png_path.read_bytes())
    if expected_size is not None:
        assert (w, h) == expected_size, f"expected {expected_size[0]}x{expected_size[1]}, got {w}x{h}"
    assert bit_depth == 8 and color_type in (2, 6), (
        f"unexpected PNG format: bit_depth={bit_depth}, color_type={color_type}"
    )
    ch = 3 if color_type == 2 else 4
    bg = (pixels[0], pixels[1], pixels[2])
    non_bg = 0
    for i in range(0, len(pixels), ch):
        if (pixels[i], pixels[i + 1], pixels[i + 2]) != bg:
            non_bg += 1
            break
    assert non_bg > 0, f"rendered PNG {png_path.name} is uniform background {bg}"


def _ok(output) -> dict:
    data = output.json()
    assert data.get("ok") is True, f"operation failed: {data}"
    return data


def _check_ok(output) -> None:
    _ok(output)


def _check_volume_from_project_query(
    query_result: dict,
    expected_total_ref: list[float],
    expected_entity_count_ref: list[int],
    label: str,
) -> None:
    items = query_result["result"]["items"]
    assert len(items) == expected_entity_count_ref[0], (
        f"{label}: entity count {len(items)} != source {expected_entity_count_ref[0]}"
    )
    total = 0.0
    for item in items:
        wb = item.get("world_bounds")
        if wb is None:
            continue
        lo = wb["min"]
        hi = wb["max"]
        dx = hi[0] - lo[0]
        dy = hi[1] - lo[1]
        dz = hi[2] - lo[2]
        total += dx * dy * dz
    diff = abs(total - expected_total_ref[0])
    assert diff <= USD_VOLUME_TOL, (
        f"{label}: total volume {total:.9f} != source {expected_total_ref[0]:.9f} (diff={diff:.3e})"
    )


def define(case) -> None:
    fixtures = case.root / "acceptance" / "0.9" / "fixtures"
    props_fixture = str(fixtures / "props.json")
    room_fixture = str(fixtures / "room.json")
    stairs_wasm = str(case.root / "tests" / "fixtures" / "plugins" / "stairs.wasm")
    stairs_json = str(case.root / "tests" / "fixtures" / "plugins" / "stairs.json")
    compare_script = str(case.root / "tools" / "compare_platforms.py")

    chain = case.chain("delivery")
    work = chain.dir
    props = str(work / "props.formora")
    game = str(work / "game.formora")
    game_usda = str(work / "game.usda")
    usd_imported = str(work / "usd_imported.formora")
    table_fbx = str(work / "table.fbx")
    table_abc = str(work / "table.abc")
    fbx_imported = str(work / "fbx_imported.formora")
    abc_imported = str(work / "abc_imported.formora")
    a_proj = str(work / "a.formora")
    b_proj = str(work / "b.formora")
    merged = str(work / "merged.formora")
    render_png = work / "render.png"
    snapshot_png = work / "snapshot.png"
    pkg_dir = work / "pkg"
    shots_dir = work / "shots"
    plat_a = work / "platform-a"
    plat_b = work / "platform-b"

    cook_target = _host_cook_target()
    expected_triple = _host_target_triple()

    # Step 1: system.info -> target matches host Rust target triple & >= 1 adapter
    def check_system_info(output) -> None:
        data = _ok(output)
        res = data["result"]
        assert res["target"] == expected_triple, (
            f"target {res['target']!r} != expected {expected_triple!r}"
        )
        adapters = res.get("adapters") or []
        assert len(adapters) >= 1, f"expected >= 1 adapter, got {adapters}"

    chain.step("step01-system-info", case.formora("system", "info"), check=check_system_info)

    # Step 2: init props.formora and batch props.json (1 table, 1 chair)
    chain.step("step02-props-init", case.formora("project", "init", "--project", props), check=_check_ok)
    chain.step(
        "step02-props-batch",
        case.formora("batch", "--project", props, "--input", props_fixture),
        check=_check_ok,
    )

    # Step 3: init game.formora, add-library props, link table, append chair, asset check (0 issues)
    chain.step("step03-game-init", case.formora("project", "init", "--project", game), check=_check_ok)
    chain.step(
        "step03-add-library",
        case.formora("asset", "add-library", "--project", game, "--name", "props", "--path", "../props.formora"),
        check=_check_ok,
    )
    chain.step(
        "step03-link-table",
        case.formora("asset", "link", "--project", game, "--library", "props", "--id", "table"),
        check=_check_ok,
    )
    chain.step(
        "step03-append-chair",
        case.formora("asset", "append", "--project", game, "--library", "props", "--id", "chair"),
        check=_check_ok,
    )

    def check_asset_clean(output) -> None:
        data = _ok(output)
        res = data["result"]
        assert res.get("passed") is True, f"asset.check failed: {res}"
        assert res.get("total_issues") == 0, f"asset.check reported issues: {res}"

    chain.step(
        "step03-asset-check",
        case.formora("asset", "check", "--project", game),
        check=check_asset_clean,
    )

    # Step 4: batch room.json (floor, camera, light, game startup camera)
    chain.step(
        "step04-room-batch",
        case.formora("batch", "--project", game, "--input", room_fixture),
        check=_check_ok,
    )

    # Capture source entity count & bounding-box volume before USD round-trip
    src_entity_count: list[int] = [0]
    src_total_volume: list[float] = [0.0]

    def record_source_stats(output) -> None:
        data = _ok(output)
        items = data["result"]["items"]
        src_entity_count[0] = len(items)
        total = 0.0
        for item in items:
            wb = item.get("world_bounds")
            if wb is None:
                continue
            lo = wb["min"]
            hi = wb["max"]
            total += (hi[0] - lo[0]) * (hi[1] - lo[1]) * (hi[2] - lo[2])
        src_total_volume[0] = total
        assert src_entity_count[0] >= 5, f"expected >= 5 entities in game.formora, got {src_entity_count[0]}"
        assert src_total_volume[0] > 0.0, "expected positive total volume in game.formora"

    chain.step(
        "step05-source-stats",
        case.formora("scene", "query", "--project", game, "--fields", "id,kind,world_bounds"),
        check=record_source_stats,
    )

    # Step 5: USD export/import round-trip (entity count & total volume match within 1e-6)
    chain.step(
        "step05-usd-export",
        case.formora("usd", "export", "--project", game, "--output", game_usda, "--overwrite", "true"),
        check=_check_ok,
    )
    chain.step(
        "step05-usd-import-init",
        case.formora("project", "init", "--project", usd_imported),
        check=_check_ok,
    )
    chain.step(
        "step05-usd-import",
        case.formora("usd", "import", "--project", usd_imported, "--file", game_usda),
        check=_check_ok,
    )

    def check_usd_stats(output) -> None:
        data = _ok(output)
        _check_volume_from_project_query(data, src_total_volume, src_entity_count, "usd_imported")

    chain.step(
        "step05-usd-compare",
        case.formora("scene", "query", "--project", usd_imported, "--fields", "id,kind,world_bounds"),
        check=check_usd_stats,
    )

    # Step 5b: FBX & Alembic round-trip smoke (#197)
    def make_min_entities_check(label: str, minimum: int):
        def check_entities(output) -> None:
            data = _ok(output)
            items = data["result"]["items"]
            assert len(items) >= minimum, (
                f"{label}: expected >= {minimum} imported entities, got {len(items)}"
            )

        return check_entities

    chain.step(
        "step05b-fbx-export",
        case.formora("fbx", "export", "--project", props, "--output", table_fbx, "--overwrite", "true"),
        check=_check_ok,
    )
    chain.step("step05b-fbx-init", case.formora("project", "init", "--project", fbx_imported), check=_check_ok)
    chain.step(
        "step05b-fbx-import",
        case.formora("fbx", "import", "--project", fbx_imported, "--file", table_fbx),
        check=_check_ok,
    )
    chain.step(
        "step05b-fbx-verify",
        case.formora("scene", "query", "--project", fbx_imported, "--fields", "id,kind"),
        check=make_min_entities_check("fbx_imported", 2),
    )
    chain.step(
        "step05b-abc-export",
        case.formora("alembic", "export", "--project", props, "--output", table_abc, "--overwrite", "true"),
        check=_check_ok,
    )
    chain.step("step05b-abc-init", case.formora("project", "init", "--project", abc_imported), check=_check_ok)
    chain.step(
        "step05b-abc-import",
        case.formora("alembic", "import", "--project", abc_imported, "--file", table_abc),
        check=_check_ok,
    )
    chain.step(
        "step05b-abc-verify",
        case.formora("scene", "query", "--project", abc_imported, "--fields", "id,kind"),
        check=make_min_entities_check("abc_imported", 2),
    )

    # Step 6: copy game.formora -> a.formora, b.formora; modify disjoint objects; merge run -> 0 conflicts
    chain.step(
        "step06-copy-branches",
        [
            sys.executable,
            "-c",
            f"import shutil; shutil.copytree({game!r}, {a_proj!r}); shutil.copytree({game!r}, {b_proj!r})",
        ],
    )
    chain.step(
        "step06-modify-a",
        case.formora(
            "scene",
            "set-transform",
            "--project",
            a_proj,
            "--id",
            "table",
            "--translation",
            "0.25,0.0,0.375",
        ),
        check=_check_ok,
    )
    chain.step(
        "step06-modify-b",
        case.formora(
            "scene",
            "set-transform",
            "--project",
            b_proj,
            "--id",
            "chair",
            "--translation",
            "1.5,0.2,0.45",
        ),
        check=_check_ok,
    )

    def check_merge_ok(output) -> None:
        data = _ok(output)
        conflicts = data["result"].get("conflicts") or []
        assert len(conflicts) == 0, f"expected 0 merge conflicts, got {conflicts}"

    chain.step(
        "step06-merge-run",
        case.formora(
            "merge",
            "run",
            "--base",
            game,
            "--ours",
            a_proj,
            "--theirs",
            b_proj,
            "--output",
            merged,
            "--overwrite",
            "true",
        ),
        check=check_merge_ok,
    )

    def check_both_mods(output) -> None:
        data = _ok(output)
        by_id = {item["id"]: item for item in data["result"]["items"]}
        table_t = by_id["table"]["transform"]["translation"]
        chair_t = by_id["chair"]["transform"]["translation"]
        assert abs(table_t[0] - 0.25) < 1e-9, f"branch a edit missing on table: {table_t}"
        assert abs(chair_t[0] - 1.5) < 1e-9 and abs(chair_t[1] - 0.2) < 1e-9, (
            f"branch b edit missing on chair: {chair_t}"
        )

    chain.step(
        "step06-verify-merged",
        case.formora("scene", "query", "--project", merged, "--fields", "id,transform"),
        check=check_both_mods,
    )

    # Step 7: install stairs WASM plugin & run stairs build (10 steps * 0.18m = 1.8m ± 1e-9)
    chain.step(
        "step07-plugin-install",
        case.formora("plugin", "install", "--project", merged, "--file", stairs_wasm, "--manifest", stairs_json),
        check=_check_ok,
    )
    chain.step(
        "step07-stairs-build",
        case.formora(
            "stairs",
            "build",
            "--project",
            merged,
            "--steps",
            str(STAIRS_STEPS),
            "--step-height",
            str(STAIRS_STEP_HEIGHT),
        ),
        check=_check_ok,
    )

    def check_stairs_bounds(output) -> None:
        data = _ok(output)
        items = [it for it in data["result"]["items"] if it["id"].startswith("step_")]
        assert len(items) == STAIRS_STEPS, f"expected {STAIRS_STEPS} stair steps, got {len(items)}"
        min_z = min(it["world_bounds"]["min"][2] for it in items)
        max_z = max(it["world_bounds"]["max"][2] for it in items)
        height = max_z - min_z
        assert abs(height - STAIRS_EXPECTED_HEIGHT) <= STAIRS_HEIGHT_TOL, (
            f"stairs Z height {height:.12f} != {STAIRS_EXPECTED_HEIGHT} (tol={STAIRS_HEIGHT_TOL})"
        )

    chain.step(
        "step07-stairs-bounds",
        case.formora("scene", "query", "--project", merged, "--fields", "id,world_bounds"),
        check=check_stairs_bounds,
    )

    # Step 8: validate merged.formora, render image (> 0 non-bg px), view snapshot, guide smoke
    def check_validate_clean(output) -> None:
        data = _ok(output)
        res = data["result"]
        assert res.get("passed") is True, f"validate failed: {res}"
        problems = res.get("problems", [])
        assert not problems, f"validate reported problems: {problems}"

    chain.step(
        "step08-validate",
        case.formora("validate", "--project", merged),
        check=check_validate_clean,
    )

    def check_render(output) -> None:
        _ok(output)
        _assert_non_background_png(render_png, (RENDER_WIDTH, RENDER_HEIGHT))

    chain.step(
        "step08-render-image",
        case.formora(
            "render",
            "image",
            "--project",
            merged,
            "--view",
            "camera:main_cam",
            "--width",
            str(RENDER_WIDTH),
            "--height",
            str(RENDER_HEIGHT),
            "--engine",
            "auto",
            "--overwrite",
            "true",
            "--output",
            str(render_png),
        ),
        timeout=120.0,
        check=check_render,
    )

    def check_snapshot(output) -> None:
        _ok(output)
        _assert_non_background_png(snapshot_png, (RENDER_WIDTH, RENDER_HEIGHT))

    chain.step(
        "step08-view-snapshot",
        case.formora(
            "view",
            "snapshot",
            "--project",
            merged,
            "--width",
            str(RENDER_WIDTH),
            "--height",
            str(RENDER_HEIGHT),
            "--output",
            str(snapshot_png),
            "--overwrite",
            "true",
        ),
        timeout=120.0,
        check=check_snapshot,
    )
    chain.step("step08-guide-list", case.formora("guide", "list"), check=_check_ok)
    chain.step("step08-guide-show", case.formora("guide", "show", "--topic", "getting-started"), check=_check_ok)

    # Step 9: budget set desktop triangles=2000000 & budget check -> passed
    chain.step(
        "step09-budget-set",
        case.formora(
            "budget",
            "set",
            "--project",
            merged,
            "--name",
            "desktop",
            "--triangles",
            str(DESKTOP_TRIANGLES_BUDGET),
        ),
        check=_check_ok,
    )

    def check_budget_passed(output) -> None:
        data = _ok(output)
        assert data["result"].get("passed") is True, f"budget check failed: {data}"

    chain.step(
        "step09-budget-check",
        case.formora("budget", "check", "--project", merged, "--name", "desktop"),
        check=check_budget_passed,
    )

    # Step 10: package build & package verify
    chain.step(
        "step10-package-build",
        case.formora(
            "package",
            "build",
            "--project",
            merged,
            "--target",
            cook_target,
            "--output",
            str(pkg_dir),
            "--overwrite",
            "true",
        ),
        timeout=120.0,
        check=_check_ok,
    )

    def check_package_verify(output) -> None:
        data = _ok(output)
        assert data["result"].get("passed") is True, f"package verify failed: {data}"

    chain.step(
        "step10-package-verify",
        case.formora("package", "verify", "--dir", str(pkg_dir)),
        check=check_package_verify,
    )

    # Prepare two deterministic platform bundle directories before removing merged.formora for Step 11.
    def stage_bundle_a(output) -> None:
        _ok(output)
        plat_a.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(merged) / "project.json", plat_a / "project.json")
        shutil.copy2(render_png, plat_a / "render.png")

    chain.step(
        "step12-prep-cook-a",
        case.formora(
            "cook",
            "build",
            "--project",
            merged,
            "--target",
            cook_target,
            "--output",
            str(plat_a / "cooked"),
            "--overwrite",
            "true",
        ),
        check=stage_bundle_a,
    )

    def stage_bundle_b(output) -> None:
        _ok(output)
        plat_b.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(merged) / "project.json", plat_b / "project.json")

    chain.step(
        "step12-prep-cook-b",
        case.formora(
            "cook",
            "build",
            "--project",
            merged,
            "--target",
            cook_target,
            "--output",
            str(plat_b / "cooked"),
            "--overwrite",
            "true",
        ),
        check=stage_bundle_b,
    )
    chain.step(
        "step12-prep-render-b",
        case.formora(
            "render",
            "image",
            "--project",
            merged,
            "--view",
            "camera:main_cam",
            "--width",
            str(RENDER_WIDTH),
            "--height",
            str(RENDER_HEIGHT),
            "--engine",
            "auto",
            "--overwrite",
            "true",
            "--output",
            str(plat_b / "render.png"),
        ),
        timeout=120.0,
        check=_check_ok,
    )

    # Step 11: delete source merged.formora, then package run --ticks 600 --render-every 600
    def check_package_run(output) -> None:
        data = _ok(output)
        res = data["result"]
        assert res.get("tick") == 600 or res.get("ticks") == 600, f"expected final tick 600, got {res}"
        pngs = sorted(shots_dir.glob("*.png"))
        assert len(pngs) == 1, f"expected 1 PNG in {shots_dir}, got {[p.name for p in pngs]}"
        _assert_non_background_png(pngs[0])

    # Remove source project right before package run by using a tiny python step.
    chain.step(
        "step11-remove-source",
        [sys.executable, "-c", f"import shutil; shutil.rmtree({merged!r})"],
    )
    chain.step(
        "step11-package-run",
        case.formora(
            "package",
            "run",
            "--dir",
            str(pkg_dir),
            "--ticks",
            "600",
            "--render-every",
            "600",
            "--output",
            str(shots_dir),
            "--overwrite",
            "true",
        ),
        timeout=120.0,
        check=check_package_run,
    )

    # Step 12: compare_platforms.py determinism check (and CI 3-platform bundles when env var is set)
    artifacts_env = os.environ.get("FORMORA_PLATFORM_ARTIFACTS_DIR")
    compare_cmd = [sys.executable, compare_script]
    if artifacts_env:
        root_dir = Path(artifacts_env)
        for name in ("linux", "windows", "macos"):
            compare_cmd.extend(["--artifact", f"{name}={root_dir / name}"])
    else:
        compare_cmd.extend(["--artifact", f"run-a={plat_a}", "--artifact", f"run-b={plat_b}"])

    def check_compare(output) -> None:
        report = json.loads(output.stdout)
        assert report.get("passed") is True, f"compare_platforms failed: {report}"
        assert report.get("project_sha256_match") is True, "project.json SHA-256 mismatch"
        assert report.get("cooked_sha256_match") is True, "cooked tree SHA-256 mismatch"

    chain.step("step12-compare-platforms", compare_cmd, check=check_compare)
