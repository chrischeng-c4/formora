"""0.2: modeling end-to-end acceptance case. See docs/acceptance.md and Milestone #3."""

from __future__ import annotations

import hashlib
import json
import struct
import sys
import zlib

BOUNDS_TOL = 0.02
FLOOR_TOL = 1e-6
EXPORT_BOUNDS_TOL = 1e-5
COLOR_TOL = 1e-5
DISPLACE_THRESHOLD = 0.005
MIN_DISPLACED_VERTS = 100
PAINT_COLOR = [0.75, 0.25, 0.125, 1.0]
VIEWS = ["front", "right", "top", "iso"]
CELL_SIZE = 256
SHEET_SIZE = CELL_SIZE * 2


def chair_batch() -> dict:
    """Seat 0.45x0.45x0.05 m, 4 cylinder legs height 0.45 m resting at z=0, and 1 backrest."""
    return {
        "operations": [
            {
                "operation": "mesh.primitive_cube",
                "input": {
                    "mesh": "seat",
                    "size": [0.45, 0.45, 0.05],
                    "translation": [0.0, 0.0, 0.425],
                },
            },
            {
                "operation": "mesh.primitive_cylinder",
                "input": {
                    "mesh": "leg_fl",
                    "radius": 0.025,
                    "height": 0.45,
                    "segments": 16,
                    "translation": [-0.175, -0.175, 0.225],
                },
            },
            {
                "operation": "mesh.primitive_cylinder",
                "input": {
                    "mesh": "leg_fr",
                    "radius": 0.025,
                    "height": 0.45,
                    "segments": 16,
                    "translation": [0.175, -0.175, 0.225],
                },
            },
            {
                "operation": "mesh.primitive_cylinder",
                "input": {
                    "mesh": "leg_bl",
                    "radius": 0.025,
                    "height": 0.45,
                    "segments": 16,
                    "translation": [-0.175, 0.175, 0.225],
                },
            },
            {
                "operation": "mesh.primitive_cylinder",
                "input": {
                    "mesh": "leg_br",
                    "radius": 0.025,
                    "height": 0.45,
                    "segments": 16,
                    "translation": [0.175, 0.175, 0.225],
                },
            },
            {
                "operation": "mesh.primitive_cube",
                "input": {
                    "mesh": "backrest",
                    "size": [0.45, 0.04, 0.45],
                    "translation": [0.0, 0.205, 0.65],
                },
            },
        ]
    }


def sculpt_strokes() -> dict:
    """Data-described brush strokes displacing the top of the blob icosphere in local space."""
    return {
        "strokes": [
            {
                "brush": "draw",
                "radius": 0.22,
                "strength": 0.08,
                "points": [
                    {"position": [0.0, 0.0, 0.3], "pressure": 1.0},
                    {"position": [0.05, 0.0, 0.295], "pressure": 1.0},
                    {"position": [-0.05, 0.0, 0.295], "pressure": 1.0},
                ],
            }
        ]
    }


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
    """Decode a non-interlaced PNG into (width, height, bit_depth, color_type, raw_scanlines) using stdlib only."""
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
                ul = out[prev_out + x - bpp] if (y > 0 and x >= bpp) else 0
                out[row_out + x] = (row_in[x] + _paeth(left, up, ul)) & 0xFF
        else:
            raise AssertionError(f"unsupported PNG filter type {filt}")
    return width, height, bit_depth, color_type, bytes(out)


def _count_rgb_pixels(png_bytes: bytes, target_hex: set[str]) -> dict[str, int]:
    """Count exact pixel occurrences of each '#rrggbb' hex color in an 8-bit RGB/RGBA PNG."""
    width, height, bit_depth, color_type, raw = _decode_png(png_bytes)
    assert bit_depth == 8 and color_type in (2, 6), f"expected 8-bit RGB/RGBA PNG, got depth={bit_depth} type={color_type}"
    channels = 3 if color_type == 2 else 4
    targets = {
        (int(h[1:3], 16), int(h[3:5], 16), int(h[5:7], 16)): h.lower() for h in target_hex
    }
    counts = {h.lower(): 0 for h in target_hex}
    for i in range(0, width * height * channels, channels):
        rgb = (raw[i], raw[i + 1], raw[i + 2])
        key = targets.get(rgb)
        if key is not None:
            counts[key] += 1
    return counts


def _paginate_vertices_script() -> str:
    """Self-contained stdlib script that snapshots all vertices of a mesh via paginated `formora mesh query`."""
    return r'''
import json
import math
import subprocess
import sys
from pathlib import Path


def query_all(binary, project, mesh, domain):
    elements = []
    offset = 0
    while True:
        res = subprocess.run(
            [
                binary, "mesh", "query",
                "--project", project,
                "--mesh", mesh,
                "--domain", domain,
                "--limit", "1000",
                "--offset", str(offset),
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        doc = json.loads(res.stdout)
        assert doc["ok"] is True, doc
        page = doc["result"]["elements"]
        total = doc["result"]["total"]
        elements.extend(page)
        if len(elements) >= total or not page:
            break
        offset += len(page)
    assert len(elements) == total, f"expected {total} {domain}s, got {len(elements)}"
    return elements


def main():
    mode = sys.argv[1]
    if mode == "snapshot":
        binary, project, mesh, out_path = sys.argv[2:6]
        verts = {e["id"]: e["position"] for e in query_all(binary, project, mesh, "vertex")}
        Path(out_path).write_text(json.dumps(verts, sort_keys=True), encoding="utf-8")
        print(json.dumps({"ok": True, "vertices": len(verts)}))
    elif mode == "compare":
        binary, project, mesh, before_path, threshold_s, min_count_s = sys.argv[2:8]
        threshold = float(threshold_s)
        min_count = int(min_count_s)
        before = json.loads(Path(before_path).read_text(encoding="utf-8"))
        after = {e["id"]: e["position"] for e in query_all(binary, project, mesh, "vertex")}
        assert set(before.keys()) == set(after.keys()), (
            f"vertex ID set changed: {len(before)} -> {len(after)}"
        )
        displaced = sum(
            1 for vid in before if math.dist(before[vid], after[vid]) > threshold
        )
        assert displaced >= min_count, (
            f"expected >= {min_count} vertices displaced > {threshold} m, got {displaced}"
        )
        print(json.dumps({"ok": True, "vertices": len(after), "displaced": displaced}))
    elif mode == "components":
        binary, project, mesh, expected_s = sys.argv[2:6]
        expected = int(expected_s)
        verts = query_all(binary, project, mesh, "vertex")
        edges = query_all(binary, project, mesh, "edge")
        parent = {v["id"]: v["id"] for v in verts}

        def find(x):
            while parent[x] != x:
                parent[x] = parent[parent[x]]
                x = parent[x]
            return x

        for e in edges:
            a, b = find(e["vertices"][0]), find(e["vertices"][1])
            if a != b:
                parent[b] = a
        roots = {find(vid) for vid in parent}
        assert len(roots) == expected, f"expected {expected} connected components, got {len(roots)}"
        print(json.dumps({"ok": True, "vertices": len(verts), "components": len(roots)}))
    else:
        raise AssertionError(f"unknown mode {mode}")


if __name__ == "__main__":
    main()
'''


def _hash_canonical(obj: object) -> str:
    payload = json.dumps(obj, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def define(case):
    chain = case.chain("chair")
    project = str(chain.dir / "chair.formora")
    imported_project = str(chain.dir / "imported.formora")
    chair_json = chain.dir / "chair.json"
    chair_json.write_text(json.dumps(chair_batch(), indent=2), encoding="utf-8")
    strokes_json = chain.dir / "strokes.json"
    strokes_json.write_text(json.dumps(sculpt_strokes(), indent=2), encoding="utf-8")
    mesh_helper = chain.dir / "mesh_helper.py"
    mesh_helper.write_text(_paginate_vertices_script(), encoding="utf-8")
    blob_before_json = str(chain.dir / "blob_before.json")
    scene_glb = str(chain.dir / "scene.glb")
    color_sheet = chain.dir / "sheet_color.png"
    id_sheet = chain.dir / "sheet_id.png"
    gpu_sheet = chain.dir / "sheet_gpu.png"

    state: dict[str, object] = {}

    def expect_rev(expected: int):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, f"expected ok=true: {doc}"
            assert doc["revision"] == expected, f"expected revision {expected}, got {doc.get('revision')}"

        return check

    def check_ok(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"

    def check_seat_validate(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        findings = doc["result"]["findings"]
        non_manifold = [f for f in findings if "non_manifold" in str(f.get("code", ""))]
        degenerate = [f for f in findings if "degenerate" in str(f.get("code", ""))]
        assert not non_manifold, f"expected 0 non-manifold findings, got {non_manifold}"
        assert not degenerate, f"expected 0 degenerate findings, got {degenerate}"
        assert doc["result"]["passed"] is True, f"mesh.validate did not pass: {doc['result']}"

    def check_boolean_union(label: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, f"{label}: {doc}"
            res = doc["result"]
            assert res["non_manifold_edges"] == 0, f"{label}: non_manifold_edges={res['non_manifold_edges']}"
            assert res["non_manifold_vertices"] == 0, f"{label}: non_manifold_vertices={res['non_manifold_vertices']}"
            assert res["volume"] > 0.0, f"{label}: expected volume > 0, got {res['volume']}"

        return check

    def check_chair_manifold(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["passed"] is True, f"chair mesh.validate failed: {res}"
        assert res["total"] == 0, f"expected 0 validate findings, got {res['findings']}"
        assert res["stats"]["euler_characteristic"] == 2, (
            f"expected closed chair Euler characteristic 2, got {res['stats']}"
        )

    def check_chair_measure(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["closed"] is True, f"expected closed chair mesh: {res}"
        assert res["volume"] > 0.0, f"expected chair volume > 0, got {res['volume']}"

    def check_sculpt(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["euler_characteristic"] == 2, f"expected Euler characteristic 2, got {res['euler_characteristic']}"
        assert res["strokes_applied"] >= 1, res

    def check_uv(label: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, f"{label}: {doc}"
            res = doc["result"]
            assert res["passed"] is True, f"{label}: uv.check failed: {res}"
            assert res["overlap_area"] == 0.0, f"{label}: overlap_area={res['overlap_area']}"
            assert res["out_of_bounds"] == 0, f"{label}: out_of_bounds={res['out_of_bounds']}"

        return check

    def check_paint_color(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["corners_modified"] > 0, f"expected corners_modified > 0: {res}"

    def check_corner_colors(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        elements = doc["result"]["elements"]
        assert elements, "expected corners in mesh.query"
        matched = 0
        for elem in elements:
            attrs = elem.get("attributes") or {}
            col = attrs.get("color") or elem.get("color")
            if col is not None:
                assert len(col) >= 3, f"unexpected corner color format: {col}"
                for i in range(min(len(col), len(PAINT_COLOR))):
                    assert abs(col[i] - PAINT_COLOR[i]) <= COLOR_TOL, (
                        f"corner color mismatch at channel {i}: expected {PAINT_COLOR[i]}, got {col[i]}"
                    )
                matched += 1
        assert matched > 0, f"expected painted corner color attributes in mesh.query, got none: {elements[:3]}"

    def save_query_snapshot(key: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            res = doc["result"]
            state[key] = (res["total"], res["stats"], _hash_canonical(res["elements"]))

        return check

    def match_query_snapshot(key: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            res = doc["result"]
            actual = (res["total"], res["stats"], _hash_canonical(res["elements"]))
            expected = state[key]
            assert actual[0] == expected[0], f"{key}: total mismatch {actual[0]} != {expected[0]}"
            assert actual[1] == expected[1], f"{key}: stats mismatch {actual[1]} != {expected[1]}"
            assert actual[2] == expected[2], f"{key}: element content hash mismatch"

        return check

    def check_chair_bounds(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        size = res["size"]
        bmin = res["min"]
        assert abs(size[0] - 0.45) <= BOUNDS_TOL, f"chair width={size[0]}, expected 0.45 +/- {BOUNDS_TOL}"
        assert abs(size[1] - 0.45) <= BOUNDS_TOL, f"chair depth={size[1]}, expected 0.45 +/- {BOUNDS_TOL}"
        assert abs(bmin[2] - 0.0) <= FLOOR_TOL, f"chair min z={bmin[2]}, expected 0.0 +/- {FLOOR_TOL}"
        state["chair_bounds"] = (res["min"], res["max"])

    def save_scene_bounds(key: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            state[key] = (doc["result"]["min"], doc["result"]["max"])

        return check

    def check_export(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        state["export_triangles"] = res["triangles"]
        assert res["triangles"] > 0, f"expected exported triangles > 0: {res}"

    def check_import(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert len(res["entities"]) >= 2, f"expected at least 2 imported entities: {res}"

    def check_imported_bounds(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        exp_min, exp_max = state["exported_bounds"]
        imp_min = doc["result"]["min"]
        imp_max = doc["result"]["max"]
        for i in range(3):
            assert abs(imp_min[i] - exp_min[i]) < EXPORT_BOUNDS_TOL, (
                f"imported min[{i}] diff: {imp_min[i]} vs {exp_min[i]}"
            )
            assert abs(imp_max[i] - exp_max[i]) < EXPORT_BOUNDS_TOL, (
                f"imported max[{i}] diff: {imp_max[i]} vs {exp_max[i]}"
            )

    def check_imported_triangles(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        expected = state["export_triangles"]
        actual = res["triangles"]
        assert actual == expected, f"triangle count mismatch: imported={actual}, exported={expected}"

    def check_color_sheet(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["width"] == SHEET_SIZE and res["height"] == SHEET_SIZE, res
        png = _decode_png(color_sheet.read_bytes())
        assert png[0] == SHEET_SIZE and png[1] == SHEET_SIZE, png[:2]

    def check_id_sheet(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        table = res["object_ids"]
        assert table, f"empty object_ids table: {res}"
        seat_hex = [h for h, name in table.items() if name == "seat"]
        blob_hex = [h for h, name in table.items() if name == "blob"]
        assert seat_hex, f"seat missing from object_ids: {table}"
        assert blob_hex, f"blob missing from object_ids: {table}"
        counts = _count_rgb_pixels(id_sheet.read_bytes(), {seat_hex[0], blob_hex[0]})
        assert counts[seat_hex[0].lower()] > 0, f"seat has 0 object_id pixels: {counts}"
        assert counts[blob_hex[0].lower()] > 0, f"blob has 0 object_id pixels: {counts}"

    # 1. project init
    chain.step("init", case.formora("project", "init", "--project", project), check=expect_rev(0))

    # 2. batch: seat, 4 legs, backrest -> revision 1
    chain.step(
        "batch-chair",
        case.formora("batch", "--project", project, "--input", str(chair_json)),
        check=expect_rev(1),
    )

    # 3. extrude / inset / bevel on seat; validate 0 non-manifold edges and 0 degenerate faces
    chain.step(
        "seat-extrude",
        case.formora(
            "mesh",
            "extrude",
            "--project",
            project,
            "--mesh",
            "seat",
            "--select",
            '{"domain":"face","where":{"normal":{"direction":[0,0,1],"angle_degrees":1}}}',
            "--distance",
            "0.01",
            "--mode",
            "region",
        ),
        check=check_ok,
    )
    chain.step(
        "seat-inset",
        case.formora(
            "mesh",
            "inset",
            "--project",
            project,
            "--mesh",
            "seat",
            "--select",
            '{"domain":"face","where":{"normal":{"direction":[0,0,1],"angle_degrees":1}}}',
            "--thickness",
            "0.02",
        ),
        check=check_ok,
    )
    chain.step(
        "seat-bevel",
        case.formora(
            "mesh",
            "bevel",
            "--project",
            project,
            "--mesh",
            "seat",
            "--select",
            '{"domain":"edge","where":{"all":[]}}',
            "--width",
            "0.004",
            "--segments",
            "1",
            "--clamp",
            "true",
        ),
        check=check_ok,
    )
    chain.step(
        "seat-validate",
        case.formora("mesh", "validate", "--project", project, "--mesh", "seat"),
        check=check_seat_validate,
    )

    # 4. boolean union combining all chair parts into one closed manifold chair mesh
    for part in ("leg_fl", "leg_fr", "leg_bl", "leg_br", "backrest"):
        chain.step(
            f"union-{part}",
            case.formora(
                "mesh",
                "boolean",
                "--project",
                project,
                "--mesh",
                "seat",
                "--tool",
                part,
                "--mode",
                "union",
            ),
            check=check_boolean_union(part),
        )
    chain.step(
        "chair-validate",
        case.formora("mesh", "validate", "--project", project, "--mesh", "seat"),
        check=check_chair_manifold,
    )
    chain.step(
        "chair-measure",
        case.formora("measure", "mesh", "--project", project, "--ids", "seat"),
        check=check_chair_measure,
    )
    chain.step(
        "chair-components",
        [sys.executable, str(mesh_helper), "components", case.formora()[0], project, "seat", "1"],
        check=check_ok,
    )

    # 5. primitive-ico-sphere level 5 + sculpt stroke
    chain.step(
        "blob-create",
        case.formora(
            "mesh",
            "primitive-ico-sphere",
            "--project",
            project,
            "--mesh",
            "blob",
            "--radius",
            "0.3",
            "--level",
            "5",
            "--translation",
            "0.9,0,0.3",
        ),
        check=check_ok,
    )
    chain.step(
        "blob-before",
        [sys.executable, str(mesh_helper), "snapshot", case.formora()[0], project, "blob", blob_before_json],
        check=check_ok,
    )
    chain.step(
        "blob-sculpt",
        case.formora(
            "sculpt",
            "stroke",
            "--project",
            project,
            "--mesh",
            "blob",
            "--input",
            str(strokes_json),
        ),
        check=check_sculpt,
    )
    chain.step(
        "blob-after",
        [
            sys.executable,
            str(mesh_helper),
            "compare",
            case.formora()[0],
            project,
            "blob",
            blob_before_json,
            str(DISPLACE_THRESHOLD),
            str(MIN_DISPLACED_VERTS),
        ],
        check=check_ok,
    )

    # 6. UV mark-seam, unwrap/project, pack, check on both models
    for model in ("seat", "blob"):
        chain.step(
            f"uv-seam-{model}",
            case.formora(
                "uv",
                "mark-seam",
                "--project",
                project,
                "--mesh",
                model,
                "--select",
                "hard_edges",
            ),
            check=check_ok,
        )
        chain.step(
            f"uv-project-{model}",
            case.formora(
                "uv",
                "project",
                "--project",
                project,
                "--mesh",
                model,
                "--method",
                "smart",
            ),
            check=check_ok,
        )
        chain.step(
            f"uv-pack-{model}",
            case.formora(
                "uv",
                "pack",
                "--project",
                project,
                "--mesh",
                model,
                "--margin",
                "0.005",
            ),
            check=check_ok,
        )
        chain.step(
            f"uv-check-{model}",
            case.formora("uv", "check", "--project", project, "--mesh", model),
            check=check_uv(model),
        )

    # 7. paint vertex-color on chair
    color_arg = ",".join(str(c) for c in PAINT_COLOR)
    chain.step(
        "paint-chair",
        case.formora(
            "paint",
            "vertex-color",
            "--project",
            project,
            "--mesh",
            "seat",
            "--layer",
            "color",
            "--color",
            color_arg,
        ),
        check=check_paint_color,
    )
    chain.step(
        "paint-verify",
        case.formora(
            "mesh",
            "query",
            "--project",
            project,
            "--mesh",
            "seat",
            "--domain",
            "corner",
            "--limit",
            "100",
        ),
        check=check_corner_colors,
    )

    # 8. reopen project in new processes; element counts and content hashes match
    for model in ("seat", "blob"):
        chain.step(
            f"query-save-{model}",
            case.formora(
                "mesh",
                "query",
                "--project",
                project,
                "--mesh",
                model,
                "--domain",
                "face",
                "--limit",
                "1000",
            ),
            check=save_query_snapshot(f"faces_{model}"),
        )
        chain.step(
            f"query-reopen-{model}",
            case.formora(
                "mesh",
                "query",
                "--project",
                project,
                "--mesh",
                model,
                "--domain",
                "face",
                "--limit",
                "1000",
            ),
            check=match_query_snapshot(f"faces_{model}"),
        )

    # 9. measure bounds on chair: width & depth 0.45 +/- 0.02 m, min z == 0 +/- 1e-6 m
    chain.step(
        "measure-chair-bounds",
        case.formora("measure", "bounds", "--project", project, "--ids", "seat"),
        check=check_chair_bounds,
    )
    chain.step(
        "measure-scene-bounds",
        case.formora("measure", "bounds", "--project", project, "--ids", "seat,blob"),
        check=save_scene_bounds("exported_bounds"),
    )

    # 10. io export --format glb, then io import into a new project
    chain.step(
        "export-glb",
        case.formora(
            "io",
            "export",
            "--project",
            project,
            "--format",
            "glb",
            "--ids",
            "seat,blob",
            "--output",
            scene_glb,
        ),
        check=check_export,
    )
    chain.step(
        "import-init",
        case.formora("project", "init", "--project", imported_project),
        check=expect_rev(0),
    )
    chain.step(
        "import-glb",
        case.formora("io", "import", "--project", imported_project, "--file", scene_glb),
        check=check_import,
    )
    chain.step(
        "imported-bounds",
        case.formora("measure", "bounds", "--project", imported_project),
        check=check_imported_bounds,
    )
    chain.step(
        "imported-triangles",
        case.formora("measure", "mesh", "--project", imported_project, "--ids", "seat,blob"),
        check=check_imported_triangles,
    )

    # 11. render contact-sheet (CPU color + object_id verification, plus GPU check skipped without adapter)
    chain.step(
        "render-color-sheet",
        case.formora(
            "render",
            "contact-sheet",
            "--project",
            project,
            "--views",
            ",".join(VIEWS),
            "--cell-size",
            str(CELL_SIZE),
            "--passes",
            "color",
            "--engine",
            "cpu",
            "--output",
            str(color_sheet),
        ),
        check=check_color_sheet,
    )
    chain.step(
        "render-id-sheet",
        case.formora(
            "render",
            "contact-sheet",
            "--project",
            project,
            "--views",
            ",".join(VIEWS),
            "--cell-size",
            str(CELL_SIZE),
            "--passes",
            "object_id",
            "--engine",
            "cpu",
            "--output",
            str(id_sheet),
        ),
        check=check_id_sheet,
    )
    chain.step(
        "render-gpu-sheet",
        case.formora(
            "render",
            "contact-sheet",
            "--project",
            project,
            "--views",
            ",".join(VIEWS),
            "--cell-size",
            str(CELL_SIZE),
            "--passes",
            "object_id",
            "--engine",
            "gpu",
            "--output",
            str(gpu_sheet),
        ),
        needs_gpu=True,
        check=check_ok,
    )
