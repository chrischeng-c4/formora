"""0.1: operation core end-to-end acceptance case. See docs/acceptance.md and Epic #2."""

from __future__ import annotations

import json
import math
import struct
import sys
import zlib

TOLERANCE = 1e-9
EXPECTED_SIZE = [4.0, 3.0, 2.8]
EXPECTED_VOLUME = 4.872
WALL_IDS = ["wall_north", "wall_south", "wall_east", "wall_west"]
ALL_IDS = ["floor", *WALL_IDS]
VIEWS = ["front", "right", "top", "iso"]
SHEET_SIZE = 1024


def room_batch() -> dict:
    """Room with floor 4x3x0.1 at (0,0,-0.05), N/S walls 4x0.1x2.7, E/W walls 0.1x2.8x2.7, and walls collection."""
    return {
        "operations": [
            {
                "operation": "scene.create",
                "input": {
                    "id": "floor",
                    "kind": "cube",
                    "size": [4.0, 3.0, 0.1],
                    "translation": [0.0, 0.0, -0.05],
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "wall_north",
                    "kind": "cube",
                    "size": [4.0, 0.1, 2.7],
                    "translation": [0.0, 1.45, 1.35],
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "wall_south",
                    "kind": "cube",
                    "size": [4.0, 0.1, 2.7],
                    "translation": [0.0, -1.45, 1.35],
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "wall_east",
                    "kind": "cube",
                    "size": [0.1, 2.8, 2.7],
                    "translation": [1.95, 0.0, 1.35],
                },
            },
            {
                "operation": "scene.create",
                "input": {
                    "id": "wall_west",
                    "kind": "cube",
                    "size": [0.1, 2.8, 2.7],
                    "translation": [-1.95, 0.0, 1.35],
                },
            },
            {"operation": "collection.create", "input": {"id": "walls"}},
            {"operation": "collection.link", "input": {"id": "walls", "add": list(WALL_IDS)}},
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


def _assert_close(actual: float, expected: float, label: str) -> None:
    assert isinstance(actual, (int, float)) and not isinstance(actual, bool), f"{label} is not numeric: {actual!r}"
    assert math.isfinite(actual) and abs(actual - expected) <= TOLERANCE, (
        f"{label}: expected {expected} +/- {TOLERANCE}, got {actual}"
    )


def _assert_vec_close(actual: list, expected: list[float], label: str) -> None:
    assert isinstance(actual, list) and len(actual) == len(expected), f"{label}: got {actual!r}"
    for i, exp in enumerate(expected):
        _assert_close(actual[i], exp, f"{label}[{i}]")


def _mcp_driver_script() -> str:
    """Self-contained Python stdlib script driving `formora mcp` for Epic #2 steps 12 and 13."""
    return r'''
import base64
import json
import struct
import subprocess
import sys
import zlib
from pathlib import Path


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def decode_png(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "invalid PNG signature"
    pos = 8
    idat = bytearray()
    ihdr = None
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        ctype = data[pos + 4 : pos + 8]
        cdata = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", cdata)
        elif ctype == b"IDAT":
            idat.extend(cdata)
        elif ctype == b"IEND":
            break
    assert ihdr is not None, "missing IHDR"
    width, height, bit_depth, color_type, comp, filt_m, interlace = ihdr
    assert comp == 0 and filt_m == 0 and interlace == 0, "unsupported PNG encoding"
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[color_type]
    bpp = max(1, (channels * bit_depth + 7) // 8)
    stride = (width * channels * bit_depth + 7) // 8
    raw = zlib.decompress(bytes(idat))
    assert len(raw) == height * (1 + stride), f"unexpected payload length {len(raw)}"
    out = bytearray(height * stride)
    for y in range(height):
        f = raw[y * (1 + stride)]
        row_in = raw[y * (1 + stride) + 1 : (y + 1) * (1 + stride)]
        ro = y * stride
        po = (y - 1) * stride
        if f == 0:
            out[ro : ro + stride] = row_in
        elif f == 1:
            for x in range(stride):
                l = out[ro + x - bpp] if x >= bpp else 0
                out[ro + x] = (row_in[x] + l) & 0xFF
        elif f == 2:
            for x in range(stride):
                u = out[po + x] if y > 0 else 0
                out[ro + x] = (row_in[x] + u) & 0xFF
        elif f == 3:
            for x in range(stride):
                l = out[ro + x - bpp] if x >= bpp else 0
                u = out[po + x] if y > 0 else 0
                out[ro + x] = (row_in[x] + ((l + u) >> 1)) & 0xFF
        elif f == 4:
            for x in range(stride):
                l = out[ro + x - bpp] if x >= bpp else 0
                u = out[po + x] if y > 0 else 0
                ul = out[po + x - bpp] if (y > 0 and x >= bpp) else 0
                out[ro + x] = (row_in[x] + paeth(l, u, ul)) & 0xFF
        else:
            raise AssertionError(f"unsupported filter {f}")
    return width, height, bit_depth, color_type, bytes(out)


def main():
    mode, binary, mcp_project, cli_project, room_json, cli_png = sys.argv[1:7]
    batch = json.loads(Path(room_json).read_text(encoding="utf-8"))
    proc = subprocess.Popen(
        [binary, "mcp", "--project", mcp_project],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    req_id = 0

    def send(obj):
        proc.stdin.write(json.dumps(obj) + "\n")
        proc.stdin.flush()

    def call(method, params=None):
        nonlocal req_id
        req_id += 1
        msg = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            msg["params"] = params
        send(msg)
        line = proc.stdout.readline()
        assert line, f"MCP closed stdout early; stderr={proc.stderr.read()}"
        resp = json.loads(line)
        assert resp.get("id") == req_id, f"mismatched id: {resp}"
        assert "error" not in resp, f"JSON-RPC error: {resp['error']}"
        return resp["result"]

    def call_tool(name, arguments):
        res = call("tools/call", {"name": name, "arguments": arguments})
        assert not res.get("isError"), f"tool {name} returned error: {res}"
        return res

    try:
        call(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "formora-accept-0.1", "version": "0.1"},
            },
        )
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})

        if mode == "project":
            r_batch = call_tool("ops_batch", {"operations": batch["operations"]})
            assert r_batch["structuredContent"]["revision"] == 1, r_batch
            r_move = call_tool(
                "ops_run",
                {
                    "operation": "scene.set_transform",
                    "input": {"id": "wall_north", "translation": [0.0, 1.95, 1.35]},
                    "expect_revision": 1,
                },
            )
            assert r_move["structuredContent"]["revision"] == 2, r_move
            r_undo = call_tool("ops_run", {"operation": "history.undo", "input": {}})
            assert r_undo["structuredContent"]["revision"] == 3, r_undo

            mcp_bytes = (Path(mcp_project) / "project.json").read_bytes()
            cli_bytes = (Path(cli_project) / "project.json").read_bytes()
            assert mcp_bytes == cli_bytes, (
                f"project.json mismatch: mcp={len(mcp_bytes)} bytes, cli={len(cli_bytes)} bytes"
            )
            print(json.dumps({"ok": True, "revision": 3, "project_bytes": len(mcp_bytes)}))
        elif mode == "render":
            res = call_tool(
                "render",
                {
                    "views": ["front", "right", "top", "iso"],
                    "cell_size": 512,
                    "passes": ["color"],
                    "engine": "cpu",
                },
            )
            images = [item for item in res.get("content", []) if item.get("type") == "image"]
            assert len(images) == 1, f"expected 1 image content block, got {len(images)}"
            assert images[0].get("mimeType") == "image/png", images[0].get("mimeType")
            mcp_png_bytes = base64.b64decode(images[0]["data"])
            cli_png_bytes = Path(cli_png).read_bytes()
            mcp_img = decode_png(mcp_png_bytes)
            cli_img = decode_png(cli_png_bytes)
            assert mcp_img[:4] == cli_img[:4] == (1024, 1024, mcp_img[2], mcp_img[3]), (
                f"PNG metadata mismatch: mcp={mcp_img[:4]} cli={cli_img[:4]}"
            )
            assert mcp_img[4] == cli_img[4], "decoded PNG pixels differ between MCP and CLI"
            print(json.dumps({"ok": True, "width": mcp_img[0], "height": mcp_img[1], "png_bytes": len(mcp_png_bytes)}))
        else:
            raise AssertionError(f"unknown mode {mode}")
    finally:
        if proc.stdin:
            proc.stdin.close()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


if __name__ == "__main__":
    main()
'''


def define(case):
    chain = case.chain("room")
    cli_project = str(chain.dir / "room.formora")
    mcp_project = str(chain.dir / "mcp.formora")
    room_json = chain.dir / "room.json"
    room_json.write_text(json.dumps(room_batch(), indent=2), encoding="utf-8")
    cli_png = chain.dir / "cli.png"
    id_png = chain.dir / "id.png"
    mcp_driver = chain.dir / "mcp_driver.py"
    mcp_driver.write_text(_mcp_driver_script(), encoding="utf-8")

    def expect_rev(expected):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, f"expected ok=true: {doc}"
            assert doc["revision"] == expected, f"expected revision {expected}, got {doc.get('revision')}"

        return check

    def check_query_walls(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        items = doc["result"]["items"]
        assert len(items) == 4, f"expected 4 walls, got {len(items)}: {items}"
        assert sorted(item["id"] for item in items) == sorted(WALL_IDS), items

    def check_bounds(expected_size):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            _assert_vec_close(doc["result"]["size"], expected_size, "bounds.size")

        return check

    def check_mesh_volume(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        _assert_close(doc["result"]["volume"], EXPECTED_VOLUME, "mesh.volume")

    def check_validate_clean(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["result"]["passed"] is True, doc
        assert doc["result"]["total"] == 0, f"expected 0 problems, got {doc['result']['total']}"

    def check_revision_conflict(output):
        doc = output.json()
        assert doc["ok"] is False, doc
        assert doc["error"]["code"] == "revision.conflict", f"unexpected error: {doc['error']}"

    def check_contact_sheet(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        result = doc["result"]
        assert result["width"] == SHEET_SIZE and result["height"] == SHEET_SIZE, result
        assert result["columns"] == 2 and result["rows"] == 2 and result["cell_size"] == 512, result
        assert result["engine"] == "cpu", result
        png = _decode_png(cli_png.read_bytes())
        assert png[0] == SHEET_SIZE and png[1] == SHEET_SIZE, f"cli.png dimensions {png[0]}x{png[1]}"

    def check_object_id(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        table = doc["result"]["object_ids"]
        assert len(table) == 5, f"expected 5 object IDs in lookup table, got {len(table)}: {table}"
        assert sorted(table.values()) == sorted(ALL_IDS), table
        assert id_png.is_file(), "id.png was not written"

    # 1. project init -> revision 0
    chain.step("init", case.formora("project", "init", "--project", cli_project), check=expect_rev(0))
    # 2. batch room.json -> revision 1
    chain.step(
        "batch",
        case.formora("batch", "--project", cli_project, "--input", str(room_json)),
        check=expect_rev(1),
    )
    # 3. query collection walls -> exactly 4 items
    chain.step(
        "query-walls",
        case.formora("query", "--project", cli_project, "--where", '{"collection":"walls"}'),
        check=check_query_walls,
    )
    # 4. measure bounds -> [4, 3, 2.8]
    chain.step(
        "measure-bounds",
        case.formora("measure", "bounds", "--project", cli_project),
        check=check_bounds(EXPECTED_SIZE),
    )
    # 5. measure mesh -> volume 4.872
    chain.step(
        "measure-mesh",
        case.formora("measure", "mesh", "--project", cli_project, "--ids", ",".join(ALL_IDS)),
        check=check_mesh_volume,
    )
    # 6. validate -> 0 problems
    chain.step(
        "validate",
        case.formora("validate", "--project", cli_project),
        check=check_validate_clean,
    )
    # 7. move wall_north -> revision 2, bounds y = 3.5
    chain.step(
        "move-wall",
        case.formora(
            "scene",
            "set-transform",
            "--project",
            cli_project,
            "--id",
            "wall_north",
            "--translation",
            "0,1.95,1.35",
            "--expect-revision",
            "1",
        ),
        check=expect_rev(2),
    )
    chain.step(
        "bounds-after-move",
        case.formora("measure", "bounds", "--project", cli_project),
        check=check_bounds([4.0, 3.5, 2.8]),
    )
    # 8. stale expect-revision -> exit 1, revision.conflict
    chain.step(
        "stale-revision",
        case.formora(
            "scene",
            "set-transform",
            "--project",
            cli_project,
            "--id",
            "wall_north",
            "--translation",
            "0,1.95,1.35",
            "--expect-revision",
            "1",
        ),
        exit=1,
        check=check_revision_conflict,
    )
    # 9. undo -> revision 3, bounds y = 3.0
    chain.step("undo", case.formora("undo", "--project", cli_project), check=expect_rev(3))
    chain.step(
        "bounds-after-undo",
        case.formora("measure", "bounds", "--project", cli_project),
        check=check_bounds(EXPECTED_SIZE),
    )
    # 10. render contact-sheet -> 1024x1024 CPU PNG
    chain.step(
        "render-contact-sheet",
        case.formora(
            "render",
            "contact-sheet",
            "--project",
            cli_project,
            "--views",
            ",".join(VIEWS),
            "--engine",
            "cpu",
            "--output",
            str(cli_png),
        ),
        check=check_contact_sheet,
    )
    # 11. render image object_id -> 5 IDs in lookup table
    chain.step(
        "render-object-id",
        case.formora(
            "render",
            "image",
            "--project",
            cli_project,
            "--view",
            "top",
            "--passes",
            "object_id",
            "--engine",
            "cpu",
            "--output",
            str(id_png),
        ),
        check=check_object_id,
    )
    # 12. MCP init + batch + move + undo -> project.json identical to CLI
    chain.step("mcp-init", case.formora("project", "init", "--project", mcp_project), check=expect_rev(0))
    chain.step(
        "mcp-parity",
        [
            sys.executable,
            str(mcp_driver),
            "project",
            case.formora()[0],
            mcp_project,
            cli_project,
            str(room_json),
            str(cli_png),
        ],
    )
    # 13. MCP render cpu 4 views cell_size 512 -> pixels match cli.png
    chain.step(
        "mcp-render",
        [
            sys.executable,
            str(mcp_driver),
            "render",
            case.formora()[0],
            mcp_project,
            cli_project,
            str(room_json),
            str(cli_png),
        ],
    )
