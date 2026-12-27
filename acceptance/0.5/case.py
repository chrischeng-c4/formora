"""0.5: physics and effects end-to-end acceptance case. See docs/acceptance.md and Epic #6."""

from __future__ import annotations

import json
import math
import struct
import zlib

EXPECTED_WALL_VOLUME = 2.4
VOLUME_REL_TOL = 1e-6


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


def _pixel_diff_fraction(png_a: tuple[int, int, int, int, bytes], png_b: tuple[int, int, int, int, bytes]) -> float:
    assert png_a[:4] == png_b[:4], f"PNG format mismatch: {png_a[:4]} vs {png_b[:4]}"
    width, height, bit_depth, color_type, buf_a = png_a
    buf_b = png_b[4]
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[color_type]
    bpp = max(1, (channels * bit_depth + 7) // 8)
    total_pixels = width * height
    diff_pixels = 0
    for i in range(0, len(buf_a), bpp):
        if buf_a[i : i + bpp] != buf_b[i : i + bpp]:
            diff_pixels += 1
    return diff_pixels / total_pixels if total_pixels > 0 else 0.0


def _ok(output) -> dict:
    doc = output.json()
    assert doc["ok"] is True, f"expected ok=true: {doc}"
    return doc


def define(case):
    # =========================================================================
    # Main Epic #6 chain: fractured wall + break event + dust particles + bake
    # =========================================================================
    wall_chain = case.chain("wall")
    wall_proj = str(wall_chain.dir / "wall.formora")
    f1_png = wall_chain.dir / "f1.png"
    f60_png = wall_chain.dir / "f60.png"

    # 1. project init
    wall_chain.step(
        "init",
        case.formora("project", "init", "--project", wall_proj),
        check=lambda out: assert_rev(_ok(out), 0),
    )
    # 2. wall cube 4 x 0.2 x 3 at (0, 0, 1.5)
    wall_chain.step(
        "create-wall",
        case.formora(
            "mesh",
            "primitive-cube",
            "--project",
            wall_proj,
            "--mesh",
            "wall",
            "--size",
            "4,0.2,3",
            "--translation",
            "0,0,1.5",
        ),
        check=_ok,
    )
    # 3. ground cube 20 x 20 x 0.2 at (0, 0, -0.1)
    wall_chain.step(
        "create-ground",
        case.formora(
            "mesh",
            "primitive-cube",
            "--project",
            wall_proj,
            "--mesh",
            "ground",
            "--size",
            "20,20,0.2",
            "--translation",
            "0,0,-0.1",
        ),
        check=_ok,
    )
    # 4. static ground body + box collider
    wall_chain.step(
        "ground-body",
        case.formora(
            "ops",
            "run",
            "physics.body_set",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"entity": "ground", "kind": "static"}),
        ),
        check=_ok,
    )
    wall_chain.step(
        "ground-collider",
        case.formora(
            "ops",
            "run",
            "physics.collider_set",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"entity": "ground", "shape": {"type": "box", "half_extents": [10, 10, 0.1]}}),
        ),
        check=_ok,
    )

    # 5. fracture wall into 80 Voronoi pieces with seed 42; check 80 pieces & volume 2.4 m^3 (rel err < 1e-6)
    def check_fracture_create(output):
        doc = _ok(output)
        res = doc["result"]
        assert res["pieces"] == 80, f"expected 80 pieces, got {res}"
        total_vol = res["total_volume"]
        rel_err = abs(total_vol - EXPECTED_WALL_VOLUME) / EXPECTED_WALL_VOLUME
        assert math.isfinite(total_vol) and rel_err < VOLUME_REL_TOL, (
            f"expected volume {EXPECTED_WALL_VOLUME} (rel err < {VOLUME_REL_TOL}), got {total_vol} (rel err {rel_err})"
        )

    wall_chain.step(
        "fracture-create",
        case.formora(
            "fracture",
            "create",
            "--project",
            wall_proj,
            "--entity",
            "wall",
            "--pieces",
            "80",
            "--seed",
            "42",
        ),
        check=check_fracture_create,
    )

    # 6. fracture.damage_set
    wall_chain.step(
        "fracture-damage-set",
        case.formora(
            "ops",
            "run",
            "fracture.damage_set",
            "--project",
            wall_proj,
            "--input",
            json.dumps(
                {
                    "entity": "wall",
                    "strength": 500,
                    "anchors": "bottom",
                    "emit_events": "wall_break",
                }
            ),
        ),
        check=_ok,
    )

    # 7. fracture.apply at frame 10
    wall_chain.step(
        "fracture-apply",
        case.formora(
            "ops",
            "run",
            "fracture.apply",
            "--project",
            wall_proj,
            "--input",
            json.dumps(
                {
                    "entity": "wall",
                    "frame": 10,
                    "point": [0, 0, 1.5],
                    "radius": 0.8,
                    "impulse": 3000,
                }
            ),
        ),
        check=_ok,
    )

    # 8. particle.system_set dust spawning on wall_break
    wall_chain.step(
        "particle-dust-set",
        case.formora(
            "ops",
            "run",
            "particle.system_set",
            "--project",
            wall_proj,
            "--input",
            json.dumps(
                {
                    "id": "dust",
                    "emitters": [
                        {
                            "spawn": {"on_event": "wall_break", "count": 50},
                            "shape": {"type": "sphere", "radius": 0.1},
                            "modules": [
                                {"type": "drag", "coefficient": 2},
                                {"type": "noise", "strength": 0.5},
                            ],
                            "lifetime": [1, 3],
                        }
                    ],
                }
            ),
        ),
        check=_ok,
    )

    # 9. sim bake frames 1..120 seed 42 -> cache main
    wall_chain.step(
        "sim-bake-main",
        case.formora(
            "sim",
            "bake",
            "--project",
            wall_proj,
            "--start",
            "1",
            "--end",
            "120",
            "--seed",
            "42",
            "--cache",
            "main",
        ),
        check=lambda out: assert_bake_range(_ok(out), "main", 1, 120),
    )

    # 10. check frame 9: broken_links == 0, particles == 0; frame 120: broken_links > 0, >=10 fallen > 0.5m, particles > 0
    def check_fracture_f9(output):
        res = _ok(output)["result"]
        assert res["broken_links"] == 0, f"frame 9 should have 0 broken_links: {res}"

    def check_particles_f9(output):
        res = _ok(output)["result"]
        count = sum(item["point_count"] for item in res.get("items", []))
        assert count == 0, f"frame 9 should have 0 particles: {res}"

    def check_fracture_f120(output):
        res = _ok(output)["result"]
        assert res["broken_links"] > 0, f"frame 120 should have broken_links > 0: {res}"
        fallen = res["pieces_fallen_over_half_metre"]
        assert fallen >= 10, f"frame 120 should have >= 10 pieces fallen > 0.5 m, got {fallen}: {res}"

    def check_particles_f120(output):
        res = _ok(output)["result"]
        count = sum(item["point_count"] for item in res.get("items", []))
        assert count > 0, f"frame 120 should have particles > 0: {res}"

    wall_chain.step(
        "inspect-fracture-f9",
        case.formora(
            "ops",
            "run",
            "fracture.inspect",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"entity": "wall", "cache": "main", "frame": 9}),
        ),
        check=check_fracture_f9,
    )
    wall_chain.step(
        "inspect-particles-f9",
        case.formora(
            "ops",
            "run",
            "sim.frame_get",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"cache": "main", "frame": 9, "channel": "points"}),
        ),
        check=check_particles_f9,
    )
    wall_chain.step(
        "inspect-fracture-f120",
        case.formora(
            "ops",
            "run",
            "fracture.inspect",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"entity": "wall", "cache": "main", "frame": 120}),
        ),
        check=check_fracture_f120,
    )
    wall_chain.step(
        "inspect-particles-f120",
        case.formora(
            "ops",
            "run",
            "sim.frame_get",
            "--project",
            wall_proj,
            "--input",
            json.dumps({"cache": "main", "frame": 120, "channel": "points"}),
        ),
        check=check_particles_f120,
    )

    # 11. determinism: rerun with seed 42 -> compare tolerance 0 exit 0
    wall_chain.step(
        "sim-bake-rerun",
        case.formora(
            "sim",
            "bake",
            "--project",
            wall_proj,
            "--start",
            "1",
            "--end",
            "120",
            "--seed",
            "42",
            "--cache",
            "rerun",
        ),
        check=lambda out: assert_bake_range(_ok(out), "rerun", 1, 120),
    )

    def check_compare_match(output):
        doc = _ok(output)
        assert doc["result"]["passed"] is True, f"expected main == rerun: {doc}"

    wall_chain.step(
        "sim-compare-rerun",
        case.formora(
            "sim",
            "compare",
            "--project",
            wall_proj,
            "--a",
            "main",
            "--b",
            "rerun",
            "--tolerance",
            "0",
        ),
        exit=0,
        check=check_compare_match,
    )

    # 12. seed sensitivity: bake seed 43 -> compare exit 2
    wall_chain.step(
        "sim-bake-other",
        case.formora(
            "sim",
            "bake",
            "--project",
            wall_proj,
            "--start",
            "1",
            "--end",
            "120",
            "--seed",
            "43",
            "--cache",
            "other",
        ),
        check=lambda out: assert_bake_range(_ok(out), "other", 1, 120),
    )

    def check_compare_diff(output):
        doc = _ok(output)
        assert doc["result"]["passed"] is False, f"expected main != other: {doc}"

    wall_chain.step(
        "sim-compare-other",
        case.formora(
            "sim",
            "compare",
            "--project",
            wall_proj,
            "--a",
            "main",
            "--b",
            "other",
            "--tolerance",
            "0",
        ),
        exit=2,
        check=check_compare_diff,
    )

    # 13. render frame 1 and frame 60 iso PNGs; verify decodable and > 1% pixel difference
    wall_chain.step(
        "render-f1",
        case.formora(
            "render",
            "image",
            "--project",
            wall_proj,
            "--view",
            "iso",
            "--cache",
            "main",
            "--frame",
            "1",
            "--engine",
            "cpu",
            "--output",
            str(f1_png),
        ),
        check=_ok,
    )

    def check_render_f60(output):
        _ok(output)
        img1 = _decode_png(f1_png.read_bytes())
        img60 = _decode_png(f60_png.read_bytes())
        assert img60[0] > 0 and img60[1] > 0, f"invalid f60 dimensions: {img60[:2]}"
        diff = _pixel_diff_fraction(img1, img60)
        assert diff > 0.01, f"expected > 1% pixel difference between frame 1 and frame 60, got {diff:.4%}"

    wall_chain.step(
        "render-f60",
        case.formora(
            "render",
            "image",
            "--project",
            wall_proj,
            "--view",
            "iso",
            "--cache",
            "main",
            "--frame",
            "60",
            "--engine",
            "cpu",
            "--output",
            str(f60_png),
        ),
        check=check_render_f60,
    )

    # =========================================================================
    # Smoke chain #167: character controller & articulated ragdoll
    # =========================================================================
    char_chain = case.chain("character-ragdoll")
    char_proj = str(char_chain.dir / "char.formora")
    char_chain.step("init", case.formora("project", "init", "--project", char_proj), check=_ok)
    char_chain.step(
        "hero-create",
        case.formora(
            "ops",
            "run",
            "scene.create",
            "--project",
            char_proj,
            "--input",
            json.dumps({"id": "hero", "kind": "empty"}),
        ),
        check=_ok,
    )
    char_chain.step(
        "character-set",
        case.formora(
            "ops",
            "run",
            "character.set",
            "--project",
            char_proj,
            "--input",
            json.dumps({"entity": "hero", "height": 1.8, "radius": 0.35, "step_height": 0.35}),
        ),
        check=_ok,
    )
    char_chain.step(
        "character-sim",
        case.formora(
            "ops",
            "run",
            "character.simulate",
            "--project",
            char_proj,
            "--input",
            json.dumps({"entity": "hero", "frames": 10, "inputs": [{"frame": 0, "move": [1.0, 0.0], "speed": 5.0}]}),
        ),
        check=_ok,
    )
    char_chain.step(
        "rig-create",
        case.formora(
            "ops",
            "run",
            "rig.create",
            "--project",
            char_proj,
            "--input",
            json.dumps({"rig": "hero_rig"}),
        ),
        check=_ok,
    )
    char_chain.step(
        "bone-hips",
        case.formora(
            "ops",
            "run",
            "rig.bone_set",
            "--project",
            char_proj,
            "--input",
            json.dumps({"rig": "hero_rig", "bone": "hips", "head": [0.0, 0.0, 1.0], "tail": [0.0, 0.0, 1.2]}),
        ),
        check=_ok,
    )
    char_chain.step(
        "bone-chest",
        case.formora(
            "ops",
            "run",
            "rig.bone_set",
            "--project",
            char_proj,
            "--input",
            json.dumps(
                {
                    "rig": "hero_rig",
                    "bone": "chest",
                    "parent": "hips",
                    "head": [0.0, 0.0, 1.2],
                    "tail": [0.0, 0.0, 1.6],
                }
            ),
        ),
        check=_ok,
    )
    char_chain.step(
        "ragdoll-create",
        case.formora(
            "ops",
            "run",
            "ragdoll.create",
            "--project",
            char_proj,
            "--input",
            json.dumps({"rig": "hero_rig", "total_mass": 70.0}),
        ),
        check=_ok,
    )
    char_chain.step(
        "ragdoll-sim",
        case.formora(
            "ops",
            "run",
            "ragdoll.simulate",
            "--project",
            char_proj,
            "--input",
            json.dumps({"ragdoll": "hero_rig", "frames": 10, "impulses": [{"bone": "chest", "impulse": [10.0, 0.0, 0.0]}]}),
        ),
        check=_ok,
    )

    # =========================================================================
    # Smoke chain #168: XPBD cloth
    # =========================================================================
    cloth_chain = case.chain("cloth")
    cloth_proj = str(cloth_chain.dir / "cloth.formora")
    cloth_chain.step("init", case.formora("project", "init", "--project", cloth_proj), check=_ok)
    cloth_chain.step(
        "flag-create",
        case.formora(
            "ops",
            "run",
            "scene.create",
            "--project",
            cloth_proj,
            "--input",
            json.dumps({"id": "flag", "kind": "plane", "size": [1.0, 1.0]}),
        ),
        check=_ok,
    )
    cloth_chain.step(
        "cloth-set",
        case.formora(
            "ops",
            "run",
            "cloth.set",
            "--project",
            cloth_proj,
            "--input",
            json.dumps({"entity": "flag", "preset": "cotton", "thickness": 0.005}),
        ),
        check=_ok,
    )
    cloth_chain.step(
        "cloth-bake",
        case.formora(
            "ops",
            "run",
            "sim.bake",
            "--project",
            cloth_proj,
            "--input",
            json.dumps({"cache": "main", "ids": ["flag"], "start": 1, "end": 5, "seed": 1}),
        ),
        check=_ok,
    )
    cloth_chain.step(
        "cloth-inspect",
        case.formora(
            "ops",
            "run",
            "cloth.inspect",
            "--project",
            cloth_proj,
            "--input",
            json.dumps({"entity": "flag", "frame": 5}),
        ),
        check=_ok,
    )

    # =========================================================================
    # Smoke chain #173: volumetric softbody
    # =========================================================================
    soft_chain = case.chain("softbody")
    soft_proj = str(soft_chain.dir / "soft.formora")
    soft_chain.step("init", case.formora("project", "init", "--project", soft_proj), check=_ok)
    soft_chain.step(
        "jelly-create",
        case.formora(
            "ops",
            "run",
            "scene.create",
            "--project",
            soft_proj,
            "--input",
            json.dumps({"id": "jelly", "kind": "cube"}),
        ),
        check=_ok,
    )
    soft_chain.step(
        "softbody-set",
        case.formora(
            "ops",
            "run",
            "softbody.set",
            "--project",
            soft_proj,
            "--input",
            json.dumps({"entity": "jelly", "resolution": 8, "stiffness": 0.5, "volume_preservation": 1.0}),
        ),
        check=_ok,
    )
    soft_chain.step(
        "softbody-bake",
        case.formora(
            "ops",
            "run",
            "sim.bake",
            "--project",
            soft_proj,
            "--input",
            json.dumps({"cache": "main", "ids": ["jelly"], "start": 1, "end": 5, "seed": 1}),
        ),
        check=_ok,
    )
    soft_chain.step(
        "softbody-inspect",
        case.formora(
            "ops",
            "run",
            "cloth.inspect",
            "--project",
            soft_proj,
            "--input",
            json.dumps({"entity": "jelly", "frame": 5}),
        ),
        check=_ok,
    )

    # =========================================================================
    # Smoke chain #170: gas smoke/fire + volume render
    # =========================================================================
    gas_chain = case.chain("gas")
    gas_proj = str(gas_chain.dir / "gas.formora")
    gas_png = gas_chain.dir / "smoke.png"
    gas_chain.step("init", case.formora("project", "init", "--project", gas_proj), check=_ok)
    gas_chain.step(
        "gas-domain-set",
        case.formora(
            "ops",
            "run",
            "gas.domain_set",
            "--project",
            gas_proj,
            "--input",
            json.dumps(
                {
                    "id": "smoke",
                    "bounds": [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
                    "voxel_size": 0.25,
                    "inflows": [
                        {
                            "shape": {"type": "sphere", "radius": 0.3},
                            "position": [0.0, 0.0, 0.5],
                            "density": 1.0,
                            "temperature": 600.0,
                            "fuel": 0.0,
                        }
                    ],
                }
            ),
        ),
        check=_ok,
    )
    gas_chain.step(
        "gas-bake",
        case.formora(
            "ops",
            "run",
            "sim.bake",
            "--project",
            gas_proj,
            "--input",
            json.dumps({"cache": "main", "ids": ["smoke"], "start": 1, "end": 4, "seed": 3}),
        ),
        check=_ok,
    )
    gas_chain.step(
        "gas-inspect",
        case.formora(
            "ops",
            "run",
            "fluid.inspect",
            "--project",
            gas_proj,
            "--input",
            json.dumps({"cache": "main", "domain": "smoke", "frame": 4}),
        ),
        check=_ok,
    )
    gas_chain.step(
        "gas-render",
        case.formora(
            "render",
            "image",
            "--project",
            gas_proj,
            "--view",
            "iso",
            "--cache",
            "main",
            "--frame",
            "4",
            "--engine",
            "cpu",
            "--output",
            str(gas_png),
        ),
        check=lambda out: (_ok(out), _decode_png(gas_png.read_bytes())),
    )

    # =========================================================================
    # Smoke chain #174: APIC/FLIP liquid
    # =========================================================================
    liq_chain = case.chain("liquid")
    liq_proj = str(liq_chain.dir / "liquid.formora")
    liq_chain.step("init", case.formora("project", "init", "--project", liq_proj), check=_ok)
    liq_chain.step(
        "liquid-domain-set",
        case.formora(
            "ops",
            "run",
            "liquid.domain_set",
            "--project",
            liq_proj,
            "--input",
            json.dumps(
                {
                    "id": "tank",
                    "bounds": [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
                    "voxel_size": 0.25,
                    "initial": [{"box": [[0.0, 0.0, 0.0], [0.5, 1.0, 0.75]]}],
                }
            ),
        ),
        check=_ok,
    )
    liq_chain.step(
        "liquid-bake",
        case.formora(
            "ops",
            "run",
            "sim.bake",
            "--project",
            liq_proj,
            "--input",
            json.dumps({"cache": "main", "ids": ["tank"], "start": 1, "end": 4, "seed": 5}),
        ),
        check=_ok,
    )
    liq_chain.step(
        "liquid-inspect",
        case.formora(
            "ops",
            "run",
            "fluid.inspect",
            "--project",
            liq_proj,
            "--input",
            json.dumps({"cache": "main", "domain": "tank", "frame": 4}),
        ),
        check=_ok,
    )


def assert_rev(doc: dict, expected: int) -> None:
    assert doc["revision"] == expected, f"expected revision {expected}, got {doc.get('revision')}"


def assert_bake_range(doc: dict, cache: str, start: int, end: int) -> None:
    res = doc["result"]
    assert res["cache"] == cache, res
    assert res["start_frame"] == start and res["end_frame"] == end, res
