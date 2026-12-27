"""Milestone 1.0 end-to-end acceptance case for five procedural sample projects."""

from __future__ import annotations

import hashlib
import json
import math
from pathlib import Path
import struct
import sys
import wave


SAMPLES_DIR = "acceptance/1.0"


def _load_json(path: Path) -> dict:
    with path.open("r", encoding="utf-8") as fh:
        return json.load(fh)


def _envelope_result(output, expected_op: str | None = None) -> dict:
    data = output.json()
    assert data.get("ok") is True, f"operation returned ok != true: {data}"
    if expected_op is not None:
        assert data.get("operation") == expected_op, (
            f"expected operation {expected_op!r}, got {data.get('operation')!r}"
        )
    return data["result"]


def _project_content_hash(project_dir: Path) -> str:
    """Compute a deterministic SHA-256 over project.json (ignoring revision) and assets/."""
    proj_json = project_dir / "project.json"
    assert proj_json.is_file(), f"missing {proj_json}"
    doc = _load_json(proj_json)
    doc.pop("revision", None)
    canonical = json.dumps(doc, sort_keys=True, separators=(",", ":")).encode("utf-8")
    hasher = hashlib.sha256()
    hasher.update(b"project.json\0")
    hasher.update(canonical)
    hasher.update(b"\0")

    assets_dir = project_dir / "assets"
    if assets_dir.is_dir():
        asset_files = sorted(
            (p for p in assets_dir.rglob("*") if p.is_file()),
            key=lambda p: p.relative_to(project_dir).as_posix(),
        )
        for p in asset_files:
            rel = p.relative_to(project_dir).as_posix().encode("utf-8")
            file_hash = hashlib.sha256(p.read_bytes()).hexdigest().encode("ascii")
            hasher.update(rel)
            hasher.update(b"\0")
            hasher.update(file_hash)
            hasher.update(b"\0")
    return hasher.hexdigest()


def _check_determinism_step(chain, case, proj_a: Path, proj_b: Path) -> None:
    def check_diff(output) -> None:
        res = _envelope_result(output, "diff.projects")
        assert res["passed"] is True, f"projects differ: {res}"
        assert res["total"] == 0, f"expected 0 diff entries, got {res['total']}: {res}"
        assert not res["left_only_assets"], f"left-only assets: {res['left_only_assets']}"
        assert not res["right_only_assets"], f"right-only assets: {res['right_only_assets']}"
        hash_a = _project_content_hash(proj_a)
        hash_b = _project_content_hash(proj_b)
        assert hash_a == hash_b, f"project content hash mismatch: {hash_a} != {hash_b}"

    chain.step(
        "determinism_diff",
        case.formora(
            "ops",
            "run",
            "diff.projects",
            "--input",
            json.dumps({"left": str(proj_a), "right": str(proj_b)}),
        ),
        check=check_diff,
    )


def _check_validate_ok(output) -> None:
    res = _envelope_result(output, "validate.run")
    assert res["passed"] is True, f"validate.run failed: {res}"
    assert res["total"] == 0, f"validate.run reported {res['total']} problems: {res}"


def _check_budget_ok(output) -> None:
    res = _envelope_result(output, "budget.check")
    assert res["passed"] is True, f"budget.check failed: {res}"
    assert not res["budget_exceeded"], f"budget exceeded: {res['budget_exceeded']}"


def _check_file_exists_cmd(path: Path) -> list[str]:
    script = (
        "import pathlib, sys; "
        "p = pathlib.Path(sys.argv[1]); "
        "sys.exit(0 if p.is_file() else (print(f'missing required sample file: {p}', file=sys.stderr) or 1))"
    )
    return [sys.executable, "-c", script, str(path)]


def _check_sample_files(chain, sample_name: str, files: list[Path]) -> None:
    for path in files:
        chain.step(
            f"require_{path.name.replace('.', '_')}",
            _check_file_exists_cmd(path),
            hint=f"missing {sample_name} sample file {path.name} under {SAMPLES_DIR}/{sample_name}/",
        )


def _define_prop(case) -> None:
    sample_dir = case.root / SAMPLES_DIR / "prop"
    batch_file = sample_dir / "batch.json"
    checklist_file = sample_dir / "checklist.json"

    chain = case.chain("prop")
    _check_sample_files(chain, "prop", [batch_file, checklist_file])

    proj_a = chain.dir / "run_a"
    proj_b = chain.dir / "run_b"
    reimport_proj = chain.dir / "reimport"
    gltf_out = chain.dir / "prop.gltf"
    preview_png = chain.dir / "preview.png"
    state: dict = {}

    for label, proj in [("a", proj_a), ("b", proj_b)]:
        chain.step(f"init_{label}", case.formora("ops", "run", "project.init", "--project", str(proj)))
        chain.step(
            f"batch_{label}",
            case.formora("batch", "--project", str(proj), "--input", str(batch_file)),
        )

    chain.step(
        "validate",
        case.formora("validate", "--project", str(proj_a)),
        check=_check_validate_ok,
    )
    chain.step(
        "budget",
        case.formora(
            "ops",
            "run",
            "budget.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"name": "sample_1_0"}),
        ),
        check=_check_budget_ok,
    )

    def check_mesh(output) -> None:
        checklist = _load_json(checklist_file)
        res = _envelope_result(output, "measure.mesh")
        assert res["closed"] is True, f"prop mesh is not closed: {res}"
        assert res["volume"] is not None and res["volume"] > 0.0, (
            f"expected positive closed volume, got {res['volume']}"
        )
        expected_euler = checklist["mesh"]["euler_characteristic"]
        assert res["euler_characteristic"] == expected_euler, (
            f"expected euler_characteristic {expected_euler}, got {res['euler_characteristic']}"
        )
        state["src_vertices"] = res["vertices"]

    def check_uv(output) -> None:
        checklist = _load_json(checklist_file)
        res = _envelope_result(output, "uv.check")
        max_overlap = float(checklist["uv"]["max_overlap_area"])
        assert res["passed"] is True, f"uv.check failed: {res}"
        assert res["overlap_pairs"] == 0, f"UV overlap pairs != 0: {res}"
        assert res["overlap_area"] <= max_overlap, (
            f"UV overlap_area {res['overlap_area']} > {max_overlap}"
        )
        assert res["out_of_bounds"] == 0, f"UV out_of_bounds != 0: {res}"

    def check_src_bounds(output) -> None:
        res = _envelope_result(output, "measure.bounds")
        assert res["min"] is not None and res["max"] is not None, f"missing bounds: {res}"
        state["src_bounds"] = res

    def check_export(output) -> None:
        res = _envelope_result(output, "io.export")
        assert res["format"] == "gltf", f"expected gltf format, got {res['format']}"
        assert gltf_out.is_file(), f"missing exported file {gltf_out}"

    def check_reimport_mesh(output) -> None:
        res = _envelope_result(output, "measure.mesh")
        assert res["closed"] is True, f"re-imported prop mesh is not closed: {res}"
        assert res["vertices"] == state["src_vertices"], (
            f"vertex count mismatch after glTF roundtrip: "
            f"{res['vertices']} != {state['src_vertices']}"
        )

    def check_reimport_bounds(output) -> None:
        checklist = _load_json(checklist_file)
        tol = float(checklist["roundtrip"]["tolerance_m"])
        res = _envelope_result(output, "measure.bounds")
        src = state["src_bounds"]
        for field in ("min", "max", "size"):
            for axis in range(3):
                diff = abs(float(res[field][axis]) - float(src[field][axis]))
                assert diff <= tol, (
                    f"roundtrip AABB {field}[{axis}] mismatch: "
                    f"{res[field][axis]} vs {src[field][axis]} (diff {diff} > {tol})"
                )

    chain.step(
        "measure_mesh",
        case.formora(
            "ops",
            "run",
            "measure.mesh",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"ids": ["prop_body"]}),
        ),
        check=check_mesh,
    )
    chain.step(
        "uv_check",
        case.formora(
            "ops",
            "run",
            "uv.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"mesh": "prop_body", "layer": "uv"}),
        ),
        check=check_uv,
    )
    chain.step(
        "measure_bounds",
        case.formora(
            "ops",
            "run",
            "measure.bounds",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"ids": ["prop_body"]}),
        ),
        check=check_src_bounds,
    )
    chain.step(
        "export_gltf",
        case.formora(
            "ops",
            "run",
            "io.export",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"ids": ["prop_body"], "output": str(gltf_out), "format": "gltf"}),
        ),
        check=check_export,
    )
    chain.step("init_reimport", case.formora("ops", "run", "project.init", "--project", str(reimport_proj)))
    chain.step(
        "import_gltf",
        case.formora(
            "ops",
            "run",
            "io.import",
            "--project",
            str(reimport_proj),
            "--input",
            json.dumps({"file": str(gltf_out), "format": "gltf"}),
        ),
    )
    chain.step(
        "reimport_mesh",
        case.formora(
            "ops",
            "run",
            "measure.mesh",
            "--project",
            str(reimport_proj),
            "--input",
            json.dumps({}),
        ),
        check=check_reimport_mesh,
    )
    chain.step(
        "reimport_bounds",
        case.formora(
            "ops",
            "run",
            "measure.bounds",
            "--project",
            str(reimport_proj),
            "--input",
            json.dumps({}),
        ),
        check=check_reimport_bounds,
    )

    def check_render(output) -> None:
        _envelope_result(output, "render.image")
        assert preview_png.is_file() and preview_png.stat().st_size > 0, (
            f"missing or empty preview PNG {preview_png}"
        )

    chain.step(
        "render",
        case.formora(
            "ops",
            "run",
            "render.image",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"engine": "cpu", "width": 128, "height": 128, "view": "iso", "output": str(preview_png)}),
        ),
        check=check_render,
    )
    _check_determinism_step(chain, case, proj_a, proj_b)


def _define_character(case) -> None:
    sample_dir = case.root / SAMPLES_DIR / "character"
    batch_file = sample_dir / "batch.json"
    checklist_file = sample_dir / "checklist.json"

    chain = case.chain("character")
    _check_sample_files(chain, "character", [batch_file, checklist_file])

    proj_a = chain.dir / "run_a"
    proj_b = chain.dir / "run_b"
    preview_png = chain.dir / "preview.png"

    for label, proj in [("a", proj_a), ("b", proj_b)]:
        chain.step(f"init_{label}", case.formora("ops", "run", "project.init", "--project", str(proj)))
        chain.step(
            f"batch_{label}",
            case.formora("batch", "--project", str(proj), "--input", str(batch_file)),
        )

    chain.step(
        "validate",
        case.formora("validate", "--project", str(proj_a)),
        check=_check_validate_ok,
    )
    chain.step(
        "budget",
        case.formora(
            "ops",
            "run",
            "budget.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"name": "sample_1_0"}),
        ),
        check=_check_budget_ok,
    )

    def check_rig(output) -> None:
        res = _envelope_result(output, "rig.validate")
        assert res["passed"] is True, f"rig.validate failed: {res}"

    def check_foot_slide(output) -> None:
        checklist = _load_json(checklist_file)
        max_slide_m = float(checklist["foot_slide"]["max_m"])
        res = _envelope_result(output, "anim.foot_slide")
        assert res["passed"] is True, f"anim.foot_slide failed: {res}"
        assert res["max_slide"] < max_slide_m, (
            f"max foot slide {res['max_slide']} m >= {max_slide_m} m"
        )
        for foot in res["feet"]:
            assert foot["intervals"] > 0, f"no contact intervals checked for {foot}"
            assert foot["passed"] is True, f"foot {foot['bone']} failed slide check: {foot}"

    def check_render(output) -> None:
        _envelope_result(output, "render.image")
        assert preview_png.is_file() and preview_png.stat().st_size > 0, (
            f"missing or empty preview PNG {preview_png}"
        )

    chain.step(
        "rig_validate",
        case.formora(
            "ops",
            "run",
            "rig.validate",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"rig": "hero"}),
        ),
        check=check_rig,
    )
    chain.step(
        "foot_slide",
        case.formora(
            "ops",
            "run",
            "anim.foot_slide",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"rig": "hero", "action": "walk", "feet": ["foot.L", "foot.R"], "max": 0.005}),
        ),
        check=check_foot_slide,
    )
    chain.step(
        "render",
        case.formora(
            "ops",
            "run",
            "render.image",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"engine": "cpu", "width": 128, "height": 128, "view": "iso", "output": str(preview_png)}),
        ),
        check=check_render,
    )
    _check_determinism_step(chain, case, proj_a, proj_b)


def _define_game(case) -> None:
    sample_dir = case.root / SAMPLES_DIR / "game"
    batch_file = sample_dir / "batch.json"
    checklist_file = sample_dir / "checklist.json"

    chain = case.chain("game")
    _check_sample_files(chain, "game", [batch_file, checklist_file])

    proj_a = chain.dir / "run_a"
    proj_b = chain.dir / "run_b"
    winning_log_a = chain.dir / "winning_a.json"
    winning_log_b = chain.dir / "winning_b.json"
    pkg_dir = chain.dir / "pkg"
    state: dict = {}

    for label, proj, log_path in [("a", proj_a, winning_log_a), ("b", proj_b, winning_log_b)]:
        def _capture_template(output, label=label) -> None:
            res = _envelope_result(output, "game.template")
            if label == "a":
                state["recommended_ticks"] = int(res["recommended_ticks"])

        chain.step(
            f"template_{label}",
            case.formora(
                "ops",
                "run",
                "game.template",
                "--project",
                str(proj),
                "--input",
                json.dumps({"name": "robot_course", "input_log": str(log_path)}),
            ),
            check=_capture_template,
        )
        chain.step(
            f"batch_{label}",
            case.formora("batch", "--project", str(proj), "--input", str(batch_file)),
        )

    chain.step(
        "validate",
        case.formora("validate", "--project", str(proj_a)),
        check=_check_validate_ok,
    )
    chain.step(
        "budget",
        case.formora(
            "ops",
            "run",
            "budget.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"name": "sample_1_0"}),
        ),
        check=_check_budget_ok,
    )

    def check_bot_win(output) -> None:
        res = _envelope_result(output, "play.run")
        ended = res.get("ended")
        assert ended is not None, f"bot did not reach an end condition: {res}"
        assert ended["outcome"] == "win", f"expected bot win outcome, got {ended}"
        state["play_hash"] = res["final_state_sha256"]

    def check_net_sim(output) -> None:
        checklist = _load_json(checklist_file)
        expected_clients = int(checklist["net"]["clients"])
        expected_ticks = int(checklist["net"]["ticks"])
        res = _envelope_result(output, "net.simulate")
        assert res["passed"] is True, f"net.simulate failed: {res}"
        assert res["clients"] == expected_clients, (
            f"expected {expected_clients} clients, got {res['clients']}"
        )
        assert res["ticks"] == expected_ticks, (
            f"expected {expected_ticks} ticks, got {res['ticks']}"
        )
        server_hash = res["server_state_sha256"]
        client_hashes = res["client_state_sha256"]
        assert len(client_hashes) == expected_clients, (
            f"expected {expected_clients} client hashes, got {client_hashes}"
        )
        for idx, chash in enumerate(client_hashes):
            assert chash == server_hash, (
                f"client {idx} state hash {chash} != server hash {server_hash}"
            )

    chain.step(
        "bot_play",
        case.formora(
            "ops",
            "run",
            "play.run",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"ticks": 600, "seed": 1003, "input_log": str(winning_log_a)}),
        ),
        check=check_bot_win,
    )
    chain.step(
        "net_simulate",
        case.formora(
            "ops",
            "run",
            "net.simulate",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"clients": 2, "ticks": 1000, "seed": 1003, "latency_ms": 0, "jitter_ms": 0, "loss": 0.0}),
        ),
        check=check_net_sim,
    )

    def _capture_sys_info(output) -> None:
        res = _envelope_result(output, "system.info")
        state["cook_target"] = res["cook_target"]

    chain.step(
        "system_info",
        case.formora("ops", "run", "system.info"),
        check=_capture_sys_info,
    )

    def _build_pkg_cmd() -> list[str]:
        script = (
            "import json, subprocess, sys; "
            "bin_p, proj_p, out_p = sys.argv[1:4]; "
            "info = json.loads(subprocess.check_output([bin_p, 'ops', 'run', 'system.info'], text=True)); "
            "target = info['result']['cook_target']; "
            "r = subprocess.run([bin_p, 'ops', 'run', 'package.build', '--project', proj_p, '--input', "
            "json.dumps({'target': target, 'output': out_p})], capture_output=True, text=True); "
            "sys.stdout.write(r.stdout); sys.stderr.write(r.stderr); sys.exit(r.returncode)"
        )
        return [sys.executable, "-c", script, case.formora()[0], str(proj_a), str(pkg_dir)]

    def check_pkg_verify(output) -> None:
        res = _envelope_result(output, "package.verify")
        assert res["passed"] is True, f"package.verify failed: {res}"

    def check_pkg_run(output) -> None:
        res = _envelope_result(output, "package.run")
        ended = res.get("ended")
        assert ended is not None and ended["outcome"] == "win", (
            f"packaged game did not win: {res}"
        )

    chain.step("package_build", _build_pkg_cmd())
    chain.step(
        "package_verify",
        case.formora(
            "ops",
            "run",
            "package.verify",
            "--input",
            json.dumps({"dir": str(pkg_dir)}),
        ),
        check=check_pkg_verify,
    )
    chain.step(
        "package_run",
        case.formora(
            "ops",
            "run",
            "package.run",
            "--input",
            json.dumps({"dir": str(pkg_dir), "ticks": 600, "seed": 1003, "inputs": str(winning_log_a)}),
        ),
        check=check_pkg_run,
    )
    _check_determinism_step(chain, case, proj_a, proj_b)


def _define_film(case) -> None:
    sample_dir = case.root / SAMPLES_DIR / "film"
    batch_file = sample_dir / "batch.json"
    checklist_file = sample_dir / "checklist.json"

    chain = case.chain("film")
    _check_sample_files(chain, "film", [batch_file, checklist_file])

    proj_a = chain.dir / "run_a"
    proj_b = chain.dir / "run_b"
    frames_dir = chain.dir / "frames"
    cue_wav = chain.dir / "cue.wav"
    avi_out = chain.dir / "film.avi"
    extracted_dir = chain.dir / "extracted"

    for label, proj in [("a", proj_a), ("b", proj_b)]:
        chain.step(f"init_{label}", case.formora("ops", "run", "project.init", "--project", str(proj)))
        chain.step(
            f"batch_{label}",
            case.formora("batch", "--project", str(proj), "--input", str(batch_file)),
        )

    # Procedurally generate lead-in silence + 440 Hz tone WAV and render CPU frames from the project.
    prep_script = """
import json, math, pathlib, struct, subprocess, sys, wave

bin_p, proj_p, checklist_p, frames_p, wav_p = sys.argv[1:6]
cl = json.loads(pathlib.Path(checklist_p).read_text(encoding="utf-8"))
fps_num = int(cl["timeline"]["fps_num"])
fps_den = int(cl["timeline"]["fps_den"])
total_frames = int(cl["timeline"]["frames"])
cue_frame = int(cl["timeline"]["cue_frame"])
width = int(cl["timeline"]["width"])
height = int(cl["timeline"]["height"])
sample_rate = int(cl["audio"]["sample_rate"])
freq_hz = float(cl["audio"]["tone_hz"])
amp = float(cl["audio"]["amplitude"])

frames_dir = pathlib.Path(frames_p)
frames_dir.mkdir(parents=True, exist_ok=True)

# Render two lit camera shots using Formora's CPU rasterizer.
shot_a = frames_dir / "_shot_a.png"
shot_b = frames_dir / "_shot_b.png"
for cam_id, dst in (("cam_a", shot_a), ("cam_b", shot_b)):
    subprocess.run(
        [
            bin_p, "ops", "run", "render.image", "--project", proj_p,
            "--input", json.dumps({
                "engine": "cpu", "width": width, "height": height,
                "view": f"camera:{cam_id}", "output": str(dst), "overwrite": True,
            }),
        ],
        check=True,
    )

# Build a deterministic minimal RGB PNG for black lead-in frames (no external assets).
import zlib
def write_black_png(path: pathlib.Path, w: int, h: int) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)
    raw = b"".join(b"\\x00" + (b"\\x00\\x00\\x00" * w) for _ in range(h))
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    png = b"\\x89PNG\\r\\n\\x1a\\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    path.write_bytes(png)

black_bytes_path = frames_dir / "_black.png"
write_black_png(black_bytes_path, width, height)
black_bytes = black_bytes_path.read_bytes()
shot_a_bytes = shot_a.read_bytes()
shot_b_bytes = shot_b.read_bytes()
cut_frame = int(cl["timeline"]["cut_frame"])

for i in range(total_frames):
    out_frame = frames_dir / f"{i:06d}.png"
    if i < cue_frame:
        out_frame.write_bytes(black_bytes)
    elif i < cut_frame:
        out_frame.write_bytes(shot_a_bytes)
    else:
        out_frame.write_bytes(shot_b_bytes)

black_bytes_path.unlink()
shot_a.unlink()
shot_b.unlink()

# Synthesize stereo PCM16 WAV: silence before cue_frame, 440 Hz sine from cue_frame onward.
samples_per_frame = sample_rate * fps_den / fps_num
total_samples = int(round(total_frames * samples_per_frame))
cue_sample = int(round(cue_frame * samples_per_frame))
with wave.open(wav_p, "wb") as wf:
    wf.setnchannels(2)
    wf.setsampwidth(2)
    wf.setframerate(sample_rate)
    buf = bytearray()
    for n in range(total_samples):
        if n < cue_sample:
            s = 0
        else:
            t = (n - cue_sample) / sample_rate
            s = int(round(32767.0 * amp * math.sin(2.0 * math.pi * freq_hz * t)))
        buf.extend(struct.pack("<hh", s, s))
    wf.writeframes(bytes(buf))
"""
    chain.step(
        "generate_media",
        [sys.executable, "-c", prep_script, case.formora()[0], str(proj_a), str(checklist_file), str(frames_dir), str(cue_wav)],
    )

    for label, proj in [("a", proj_a), ("b", proj_b)]:
        chain.step(
            f"import_video_{label}",
            case.formora(
                "ops",
                "run",
                "media.import",
                "--project",
                str(proj),
                "--input",
                json.dumps({"id": "short_video", "file": str(frames_dir)}),
            ),
        )
        chain.step(
            f"import_audio_{label}",
            case.formora(
                "ops",
                "run",
                "audio.import",
                "--project",
                str(proj),
                "--input",
                json.dumps({"id": "cue_tone", "file": str(cue_wav)}),
            ),
        )
        chain.step(
            f"timeline_{label}",
            case.formora(
                "batch",
                "--project",
                str(proj),
                "--input",
                json.dumps({
                    "operations": [
                        {
                            "operation": "edit.create",
                            "input": {
                                "id": "main_edit",
                                "fps_num": 24,
                                "fps_den": 1,
                                "width": 64,
                                "height": 48,
                                "sample_rate": 48000,
                            },
                        },
                        {
                            "operation": "edit.add_clip",
                            "input": {
                                "edit": "main_edit",
                                "track": "v1",
                                "id": "v_clip",
                                "media": "short_video",
                                "at": 0,
                                "source_start": 0,
                                "frames": 24,
                            },
                        },
                        {
                            "operation": "edit.add_clip",
                            "input": {
                                "edit": "main_edit",
                                "track": "a1",
                                "id": "a_clip",
                                "media": "cue_tone",
                                "at": 0,
                                "source_start": 0,
                                "frames": 24,
                            },
                        },
                    ]
                }),
            ),
        )

    chain.step(
        "validate",
        case.formora("validate", "--project", str(proj_a)),
        check=_check_validate_ok,
    )
    chain.step(
        "budget",
        case.formora(
            "ops",
            "run",
            "budget.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"name": "sample_1_0"}),
        ),
        check=_check_budget_ok,
    )
    chain.step(
        "edit_render",
        case.formora(
            "ops",
            "run",
            "edit.render",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"edit": "main_edit", "output": str(avi_out), "codec": "png", "overwrite": True}),
        ),
    )

    def check_probe(output) -> None:
        cl = _load_json(checklist_file)
        fps_num = int(cl["timeline"]["fps_num"])
        fps_den = int(cl["timeline"]["fps_den"])
        expected_frames = int(cl["timeline"]["frames"])
        tol_frames = int(cl["tolerance"]["max_frame_diff"])
        frame_dur = fps_den / fps_num
        expected_dur = expected_frames * frame_dur

        res = _envelope_result(output, "video.probe")
        assert res["has_audio"] is True, f"rendered AVI has no audio track: {res}"
        assert abs(int(res["frames"]) - expected_frames) <= tol_frames, (
            f"frame count {res['frames']} differs from {expected_frames} by more than {tol_frames}"
        )
        assert abs(float(res["duration"]) - expected_dur) <= frame_dur * tol_frames, (
            f"video duration {res['duration']}s differs from {expected_dur}s by more than {frame_dur * tol_frames}s"
        )

    chain.step(
        "video_probe",
        case.formora(
            "ops",
            "run",
            "video.probe",
            "--input",
            json.dumps({"file": str(avi_out)}),
        ),
        check=check_probe,
    )
    chain.step(
        "video_extract",
        case.formora(
            "ops",
            "run",
            "video.extract_frames",
            "--input",
            json.dumps({"file": str(avi_out), "output": str(extracted_dir)}),
        ),
    )

    def check_audio_measure(output) -> None:
        cl = _load_json(checklist_file)
        expected_hz = float(cl["audio"]["tone_hz"])
        res = _envelope_result(output, "audio.measure")
        assert res["peak_dbfs"] > -20.0, f"cue audio peak too quiet: {res}"
        assert abs(float(res["dominant_hz"]) - expected_hz) <= 15.0, (
            f"dominant Hz {res['dominant_hz']} != expected {expected_hz}"
        )

    chain.step(
        "audio_measure",
        case.formora(
            "ops",
            "run",
            "audio.measure",
            "--input",
            json.dumps({"file": str(extracted_dir / "audio.wav"), "start": 0.25, "duration": 0.5}),
        ),
        check=check_audio_measure,
    )

    av_sync_script = """
import json, pathlib, struct, sys, wave, zlib

extracted_p, checklist_p = sys.argv[1:3]
extracted = pathlib.Path(extracted_p)
cl = json.loads(pathlib.Path(checklist_p).read_text(encoding="utf-8"))
fps_num = int(cl["timeline"]["fps_num"])
fps_den = int(cl["timeline"]["fps_den"])
frame_dur = fps_den / fps_num
expected_cue_frame = int(cl["timeline"]["cue_frame"])
tol_frames = int(cl["tolerance"]["max_frame_diff"])

# Detect first non-black extracted video frame by decoding RGB/RGBA PNG scanlines.
def paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c

def png_mean_luma(path: pathlib.Path) -> float:
    data = path.read_bytes()
    assert data[:8] == b"\\x89PNG\\r\\n\\x1a\\n", f"not a PNG: {path}"
    pos = 8
    idat = bytearray()
    w = h = color_type = 0
    while pos < len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        tag = data[pos + 4:pos + 8]
        payload = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if tag == b"IHDR":
            w, h, bit_depth, color_type, _, _, _ = struct.unpack(">IIBBBBB", payload)
            assert bit_depth == 8 and color_type in (2, 6), f"unsupported PNG format: {bit_depth}/{color_type}"
        elif tag == b"IDAT":
            idat.extend(payload)
        elif tag == b"IEND":
            break
    bpp = 3 if color_type == 2 else 4
    stride = w * bpp
    raw = zlib.decompress(bytes(idat))
    prev = bytearray(stride)
    total = 0
    idx = 0
    for _ in range(h):
        ftype = raw[idx]
        idx += 1
        row = bytearray(raw[idx:idx + stride])
        idx += stride
        if ftype == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev[i]
                ul = prev[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + paeth(left, up, ul)) & 0xFF
        prev = row
        for x in range(0, stride, bpp):
            total += row[x] + row[x + 1] + row[x + 2]
    return total / (w * h * 3)

frame_files = sorted(extracted.glob("[0-9]*.png"))
assert frame_files, f"no extracted frames in {extracted}"
video_onset_frame = None
for i, fp in enumerate(frame_files):
    if png_mean_luma(fp) > 5.0:
        video_onset_frame = i
        break
assert video_onset_frame is not None, "all extracted video frames are black"
video_onset_s = video_onset_frame * frame_dur

wav_path = extracted / "audio.wav"
assert wav_path.is_file(), f"missing extracted {wav_path}"
with wave.open(str(wav_path), "rb") as wf:
    sr = wf.getframerate()
    ch = wf.getnchannels()
    sw = wf.getsampwidth()
    assert sw == 2, f"expected 16-bit PCM WAV, got {sw * 8}-bit"
    raw = wf.readframes(wf.getnframes())
samples = struct.unpack("<" + "h" * (len(raw) // 2), raw)
threshold = int(32767 * 0.01)
audio_onset_sample = None
for idx in range(0, len(samples), ch):
    if max(abs(samples[idx + c]) for c in range(ch)) > threshold:
        audio_onset_sample = idx // ch
        break
assert audio_onset_sample is not None, "extracted audio is completely silent"
audio_onset_s = audio_onset_sample / sr

diff_s = abs(audio_onset_s - video_onset_s)
expected_s = expected_cue_frame * frame_dur
assert abs(video_onset_s - expected_s) <= frame_dur * tol_frames, (
    f"video onset {video_onset_s:.6f}s != expected {expected_s:.6f}s"
)
assert diff_s <= frame_dur * tol_frames, (
    f"A/V onset drift {diff_s:.6f}s exceeds {tol_frames} frame(s) ({frame_dur * tol_frames:.6f}s): "
    f"video={video_onset_s:.6f}s audio={audio_onset_s:.6f}s"
)
print(json.dumps({
    "video_onset_frame": video_onset_frame,
    "video_onset_s": video_onset_s,
    "audio_onset_sample": audio_onset_sample,
    "audio_onset_s": audio_onset_s,
    "av_diff_s": diff_s,
    "max_allowed_s": frame_dur * tol_frames,
}))
"""
    chain.step(
        "av_sync_check",
        [sys.executable, "-c", av_sync_script, str(extracted_dir), str(checklist_file)],
    )
    _check_determinism_step(chain, case, proj_a, proj_b)


def _define_world(case) -> None:
    sample_dir = case.root / SAMPLES_DIR / "world"
    batch_file = sample_dir / "batch.json"
    flight_file = sample_dir / "flight.json"
    checklist_file = sample_dir / "checklist.json"

    chain = case.chain("world")
    _check_sample_files(chain, "world", [batch_file, flight_file, checklist_file])

    proj_a = chain.dir / "run_a"
    proj_b = chain.dir / "run_b"
    report_json = chain.dir / "traverse_report.json"

    for label, proj in [("a", proj_a), ("b", proj_b)]:
        chain.step(f"init_{label}", case.formora("ops", "run", "project.init", "--project", str(proj)))
        chain.step(
            f"batch_{label}",
            case.formora("batch", "--project", str(proj), "--input", str(batch_file)),
        )

    chain.step(
        "validate",
        case.formora("validate", "--project", str(proj_a)),
        check=_check_validate_ok,
    )
    chain.step(
        "budget",
        case.formora(
            "ops",
            "run",
            "budget.check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"name": "sample_1_0"}),
        ),
        check=_check_budget_ok,
    )

    def check_precision(output) -> None:
        res = _envelope_result(output, "world.precision_check")
        assert res["passed"] is True, f"world.precision_check failed: {res}"

    def check_traverse(output) -> None:
        cl = _load_json(checklist_file)
        min_dist = float(cl["traversal"]["min_distance_m"])
        res = _envelope_result(output, "world.traverse")
        assert res["total_distance_m"] >= min_dist, (
            f"camera travel distance {res['total_distance_m']}m < {min_dist}m"
        )
        assert res["peak_resident_bytes"] <= res["budget_bytes"], (
            f"peak resident {res['peak_resident_bytes']} > budget {res['budget_bytes']}"
        )
        assert res["peak_heap_bytes"] <= res["peak_heap_limit_bytes"], (
            f"peak heap {res['peak_heap_bytes']} > limit {res['peak_heap_limit_bytes']}"
        )
        assert res["total_missing_cells"] == 0, (
            f"streaming missed {res['total_missing_cells']} cells: {res}"
        )
        assert report_json.is_file(), f"missing traverse report {report_json}"

    def _run_traverse_cmd() -> list[str]:
        script = (
            "import json, pathlib, subprocess, sys; "
            "bin_p, proj_p, flight_p, cl_p, report_p = sys.argv[1:6]; "
            "cl = json.loads(pathlib.Path(cl_p).read_text(encoding='utf-8')); "
            "tr = cl['traversal']; "
            "payload = {"
            "'path': flight_p, "
            "'budget_mib': tr['budget_mib'], "
            "'load_radius_m': tr['load_radius_m'], "
            "'unload_radius_m': tr['unload_radius_m'], "
            "'report': report_p"
            "}; "
            "r = subprocess.run([bin_p, 'ops', 'run', 'world.traverse', '--project', proj_p, '--input', "
            "json.dumps(payload)], capture_output=True, text=True); "
            "sys.stdout.write(r.stdout); sys.stderr.write(r.stderr); sys.exit(r.returncode)"
        )
        return [sys.executable, "-c", script, case.formora()[0], str(proj_a), str(flight_file), str(checklist_file), str(report_json)]

    chain.step(
        "precision_check",
        case.formora(
            "ops",
            "run",
            "world.precision_check",
            "--project",
            str(proj_a),
            "--input",
            json.dumps({"max_error_m": 0.001}),
        ),
        check=check_precision,
    )
    chain.step("traverse", _run_traverse_cmd(), check=check_traverse)
    _check_determinism_step(chain, case, proj_a, proj_b)


def define(case) -> None:
    _define_prop(case)
    _define_character(case)
    _define_game(case)
    _define_film(case)
    _define_world(case)
