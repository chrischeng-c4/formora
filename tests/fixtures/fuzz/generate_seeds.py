#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Deterministically generate the compact (< 4 KiB per file) seed corpus for #207."""
import base64
import json
import os
import struct
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))


def write(name: str, data: bytes) -> None:
    assert len(data) < 4096, f"{name} exceeds 4 KiB ({len(data)} bytes)"
    with open(os.path.join(HERE, name), "wb") as f:
        f.write(data)


def build_triangle_glb() -> bytes:
    positions = struct.pack("<9f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
    indices = struct.pack("<3H2x", 0, 1, 2)
    bin_chunk = positions + indices
    doc = {
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "Tri"}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "buffers": [{"byteLength": len(bin_chunk)}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": len(positions), "target": 34962},
            {"buffer": 0, "byteOffset": len(positions), "byteLength": 6, "target": 34963},
        ],
        "accessors": [
            {
                "bufferView": 0,
                "componentType": 5126,
                "count": 3,
                "type": "VEC3",
                "min": [0, 0, 0],
                "max": [1, 1, 0],
            },
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
        ],
    }
    json_bytes = json.dumps(doc, separators=(",", ":")).encode("utf-8")
    while len(json_bytes) % 4 != 0:
        json_bytes += b" "
    total = 12 + 8 + len(json_bytes) + 8 + len(bin_chunk)
    return (
        struct.pack("<III", 0x46546C67, 2, total)
        + struct.pack("<II", len(json_bytes), 0x4E4F534A)
        + json_bytes
        + struct.pack("<II", len(bin_chunk), 0x004E4942)
        + bin_chunk
    )


def build_cube_gltf() -> bytes:
    positions = struct.pack("<9f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
    indices = struct.pack("<3H", 0, 1, 2)
    raw = positions + indices
    uri = "data:application/octet-stream;base64," + base64.b64encode(raw).decode("ascii")
    doc = {
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "Seed"}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "buffers": [{"uri": uri, "byteLength": len(raw)}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": len(positions)},
            {"buffer": 0, "byteOffset": len(positions), "byteLength": len(indices)},
        ],
        "accessors": [
            {
                "bufferView": 0,
                "componentType": 5126,
                "count": 3,
                "type": "VEC3",
                "min": [0, 0, 0],
                "max": [1, 1, 0],
            },
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
        ],
    }
    return (json.dumps(doc, indent=1) + "\n").encode("utf-8")


def build_bin_stl() -> bytes:
    header = b"Formora fuzz seed binary STL".ljust(80, b"\x00")
    tri = struct.pack(
        "<12fH",
        0.0, 0.0, 1.0,
        0.0, 0.0, 0.0,
        1.0, 0.0, 0.0,
        0.0, 1.0, 0.0,
        0,
    )
    return header + struct.pack("<I", 1) + tri


def build_bin_ply() -> bytes:
    header = (
        "ply\n"
        "format binary_little_endian 1.0\n"
        "element vertex 3\n"
        "property float x\n"
        "property float y\n"
        "property float z\n"
        "element face 1\n"
        "property list uchar int vertex_indices\n"
        "end_header\n"
    ).encode("ascii")
    verts = struct.pack("<9f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0)
    face = struct.pack("<B3i", 3, 0, 1, 2)
    return header + verts + face


def build_usdz(usda: bytes) -> bytes:
    name = b"scene.usda"
    crc = zlib.crc32(usda) & 0xFFFFFFFF
    fixed_lfh = 30 + len(name)
    pad = (64 - (fixed_lfh % 64)) % 64
    extra = b""
    if pad:
        if pad < 4:
            pad += 64
        extra = struct.pack("<HH", 0x1986, pad - 4) + b"\x00" * (pad - 4)
    lfh = (
        struct.pack(
            "<IHHHHHIIIHH",
            0x04034B50, 20, 0, 0, 0, 0, crc, len(usda), len(usda), len(name), len(extra),
        )
        + name
        + extra
    )
    cd = (
        struct.pack(
            "<IHHHHHHIIIHHHHHII",
            0x02014B50, 20, 20, 0, 0, 0, 0, crc, len(usda), len(usda),
            len(name), 0, 0, 0, 0, 0, 0,
        )
        + name
    )
    eocd = struct.pack(
        "<IHHHHIIH",
        0x06054B50, 0, 0, 1, 1, len(cd), len(lfh) + len(usda), 0,
    )
    return lfh + usda + cd + eocd


def _fbx_prop_i32(v: int) -> bytes:
    return b"I" + struct.pack("<i", v)


def _fbx_prop_i64(v: int) -> bytes:
    return b"L" + struct.pack("<q", v)


def _fbx_prop_str(s: str) -> bytes:
    b = s.encode("utf-8")
    return b"S" + struct.pack("<I", len(b)) + b


def _fbx_prop_darr(vals: list[float], compress: bool) -> bytes:
    raw = struct.pack(f"<{len(vals)}d", *vals)
    if compress:
        payload = zlib.compress(raw)
        return b"d" + struct.pack("<III", len(vals), 1, len(payload)) + payload
    return b"d" + struct.pack("<III", len(vals), 0, len(raw)) + raw


def _fbx_prop_iarr(vals: list[int], compress: bool) -> bytes:
    raw = struct.pack(f"<{len(vals)}i", *vals)
    if compress:
        payload = zlib.compress(raw)
        return b"i" + struct.pack("<III", len(vals), 1, len(payload)) + payload
    return b"i" + struct.pack("<III", len(vals), 0, len(raw)) + raw


def _fbx_node(name: str, props: list[bytes], children: list[bytes], offset: int, v75: bool) -> bytes:
    nb = name.encode("ascii")
    prop_bytes = b"".join(props)
    hdr_size = 25 if v75 else 13
    null_size = hdr_size
    child_pos = offset + hdr_size + len(nb) + len(prop_bytes)
    child_buf = bytearray()
    for fn in children:
        data = fn(child_pos + len(child_buf))
        child_buf.extend(data)
    if children:
        child_buf.extend(b"\x00" * null_size)
    end_off = child_pos + len(child_buf)
    if v75:
        hdr = struct.pack("<QQQB", end_off, len(props), len(prop_bytes), len(nb))
    else:
        hdr = struct.pack("<IIIB", end_off, len(props), len(prop_bytes), len(nb))
    return hdr + nb + prop_bytes + bytes(child_buf)


def build_fbx(version: int) -> bytes:
    v75 = version >= 7500
    magic = b"Kaydara FBX Binary  \x00\x1a\x00" + struct.pack("<I", version)
    null_size = 25 if v75 else 13

    def mk(name, props, children=()):
        return lambda off: _fbx_node(name, props, list(children), off, v75)

    geom = mk(
        "Geometry",
        [_fbx_prop_i64(100), _fbx_prop_str("Tri\x00\x01Geometry"), _fbx_prop_str("Mesh")],
        [
            mk("Vertices", [_fbx_prop_darr([0, 0, 0, 1, 0, 0, 0, 1, 0], compress=True)]),
            mk("PolygonVertexIndex", [_fbx_prop_iarr([0, 1, -3], compress=True)]),
        ],
    )
    model = mk(
        "Model",
        [_fbx_prop_i64(200), _fbx_prop_str("Tri\x00\x01Model"), _fbx_prop_str("Mesh")],
    )
    objects = mk("Objects", [], [geom, model])
    conns = mk(
        "Connections",
        [],
        [
            mk("C", [_fbx_prop_str("OO"), _fbx_prop_i64(100), _fbx_prop_i64(200)]),
            mk("C", [_fbx_prop_str("OO"), _fbx_prop_i64(200), _fbx_prop_i64(0)]),
        ],
    )
    header_ext = mk("FBXHeaderExtension", [], [mk("FBXVersion", [_fbx_prop_i32(version)])])
    out = bytearray(magic)
    for node_fn in (header_ext, objects, conns):
        out.extend(node_fn(len(out)))
    out.extend(b"\x00" * null_size)
    out.extend(bytes.fromhex("fa bc ab 09 d0 c8 d4 66 b1 76 fb 83 1c f7 26 7e"))
    return bytes(out)


def build_ogawa_abc() -> bytes:
    """Minimal Ogawa container with root group holding an empty child data block."""
    buf = bytearray(b"Ogawa\xff\x00\x01")
    buf.extend(struct.pack("<Q", 16))
    # Root group at offset 16: count = 1, child = data at offset 32 (with DATA_FLAG).
    buf.extend(struct.pack("<Q", 1))
    buf.extend(struct.pack("<Q", (1 << 63) | 32))
    # Data block at offset 32: length = 4, payload = b"seed"
    buf.extend(struct.pack("<Q", 4))
    buf.extend(b"seed")
    return bytes(buf)


def build_1x1_png() -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0)
    idat = zlib.compress(b"\x00\x80\x40\x20\xff")
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def build_mini_wasm() -> bytes:
    # Minimal valid WASM binary exporting memory, alloc(i32)->i32, run(i32,i32)->i64.
    def sec(sid: int, payload: bytes) -> bytes:
        return bytes([sid, len(payload)]) + payload

    def vec(items: list[bytes]) -> bytes:
        return bytes([len(items)]) + b"".join(items)

    def name_b(s: str) -> bytes:
        b = s.encode("ascii")
        return bytes([len(b)]) + b

    types = sec(1, vec([b"\x60\x01\x7f\x01\x7f", b"\x60\x02\x7f\x7f\x01\x7e"]))
    funcs = sec(3, vec([b"\x00", b"\x01"]))
    mems = sec(5, vec([b"\x00\x01"]))
    exports = sec(
        7,
        vec([
            name_b("memory") + b"\x02\x00",
            name_b("alloc") + b"\x00\x00",
            name_b("run") + b"\x00\x01",
        ]),
    )
    # alloc: return 0; run: return 0i64
    code_alloc = b"\x00\x41\x00\x0b"
    code_run = b"\x00\x42\x00\x0b"
    code = sec(
        10,
        vec([
            bytes([len(code_alloc)]) + code_alloc,
            bytes([len(code_run)]) + code_run,
        ]),
    )
    return b"\x00asm\x01\x00\x00\x00" + types + funcs + mems + exports + code


def main() -> None:
    write("cube.gltf", build_cube_gltf())
    write("triangle.glb", build_triangle_glb())
    write("triangle.obj", b"mtllib simple.mtl\nusemtl seed_mat\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n")
    write("simple.mtl", b"newmtl seed_mat\nKd 0.5 0.5 0.5\n")
    write(
        "triangle_ascii.stl",
        b"solid tri\n  facet normal 0 0 1\n    outer loop\n"
        b"      vertex 0 0 0\n      vertex 1 0 0\n      vertex 0 1 0\n"
        b"    endloop\n  endfacet\nendsolid tri\n",
    )
    write("triangle_bin.stl", build_bin_stl())
    write(
        "triangle_ascii.ply",
        b"ply\nformat ascii 1.0\nelement vertex 3\n"
        b"property float x\nproperty float y\nproperty float z\n"
        b"element face 1\nproperty list uchar int vertex_indices\nend_header\n"
        b"0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n",
    )
    write("triangle_bin.ply", build_bin_ply())
    model_doc = {
        "schema_version": 1,
        "revision": 0,
        "time_seconds": 0.0,
        "entities": {
            "root": {
                "name": "Seed",
                "parent": None,
                "transform": {"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]},
                "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "tri"}, "material": None},
            }
        },
        "materials": {},
        "mesh_assets": {
            "tri": {
                "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
                "triangles": {"f": {"vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": None, "material_slot": None}},
                "material_slots": [],
            }
        },
        "doors": {},
        "active_camera": None,
        "annotations": [],
    }
    write("model_package.json", (json.dumps(model_doc, indent=1) + "\n").encode("utf-8"))
    usda = (
        b'#usda 1.0\n(\n    defaultPrim = "Tri"\n    metersPerUnit = 1\n    upAxis = "Z"\n)\n'
        b'def Mesh "Tri"\n{\n'
        b'    int[] faceVertexCounts = [3]\n'
        b'    int[] faceVertexIndices = [0, 1, 2]\n'
        b'    point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]\n'
        b'}\n'
    )
    write("cube.usda", usda)
    write("cube.usdz", build_usdz(usda))
    write("mini_74.fbx", build_fbx(7400))
    write("mini_75.fbx", build_fbx(7500))
    write("mini.abc", build_ogawa_abc())
    write("pixel.png", build_1x1_png())
    write("mini_plugin.wasm", build_mini_wasm())
    print("Generated 16 compact seed files in tests/fixtures/fuzz/")


if __name__ == "__main__":
    main()
